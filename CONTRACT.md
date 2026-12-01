# Kontrak bersama Kocek Rust

Semua lane WAJIB mengikuti kontrak ini. Jangan mengubah file di luar scope lane masing-masing.
Bahasa UI = Bahasa Indonesia. Kode/identifiers = Inggris atau Indonesia (campur boleh).

## Aturan finansial (bug lama dicegah di sini)
1. Uang = `i64` **cents**. Tidak pernah `f64`. `1500000` rupiah = `150000000` cents.
2. Tanggal finance = `String` `YYYY-MM-DD` WIB. Timestamp = ISO UTC dari `now_utc_iso()`.
3. Setiap query HARUS `WHERE user_id = ?`. Tidak ada IDOR.
4. Setiap transaksi/utang ditulis dalam `sqlx::Transaction` + `UPDATE accounts SET saldo_cents = saldo_cents + ?`.
5. Semua POST mutasi terima `ref_key` (dari form hidden input / header) dan simpan ke `request_keys`
   via `INSERT OR IGNORE`; kalau 0 row → respons sudah pernah dibuat, kembalikan redirect tanpa effek.
6. Jangan pernah pakai `DATABASE_URL` lingkungan. DB lokal = `kocek.db` (lihat `KOCEK_DB`).

## Helper yang tersedia
- `crate::error::{AppError, AppResult}` — `AppError::bad(msg)`, `::internal(msg)`, `::NotFound`, `::Unauthorized`.
- `crate::state::AppState { db: SqlitePool, templates: Arc<Environment> }`
- `crate::views::{base_ctx(&state,user_id).await, render(&state, "x.html", ctx), rupiah, rupiah_short}`
- `crate::auth::{CurrentUser(i64), hash_password, verify_password, create_session, delete_session, set_cookie, clear_cookie, token_from_headers}`
- `crate::time::{now_wib, today_wib, current_month_wib, now_utc_iso, add_months_clamped, parse_ymd, valid_month, bulan_label}`
- `crate::db::get_setting_cents(&db, user_id, key, default)`
- Filter template: `|rupiah`, `|rupiah_short`, `|bulan_label`.

Pola handler:
```rust
pub async fn halaman(State(state): State<AppState>, CurrentUser(uid): CurrentUser)
    -> AppResult<Html<String>>
{
    let mut ctx = base_ctx(&state, uid).await?;
    ctx.insert("items".into(), serde_json::json!([...]));
    render(&state, "nama.html", ctx)
}
```
Pola POST: `Form<T>` → validasi → `sqlx::Transaction` → `Redirect::to("/...").into_response()`.
Gunakan `AppResult<Response>` untuk handler POST.

## Template & context (designer membuat file, backend mengisi key ini)

`base.html` — blok `title`, `content`; context global: `user` (id,email,nama), `bulan`, `tahun`.
Navigation: `/`, `/akun`, `/transaksi`, `/cicilan`, `/piutang`, `/budget`, `/goals`, `/recurring`, `/laporan`, `/settings`, `/auth/logout`.

| Template | Context tambahan |
|---|---|
| `login.html`, `register.html` | `error` (string\|none) |
| `dashboard.html` | `summary` {pemasukan_cents, pengeluaran_cents, net_cents, saldo_cents}; `cashflow` [{bulan,label,pemasukan_cents,pengeluaran_cents}]; `kategori` [{nama,warna,jumlah_cents}]; `jatuh_tempo` [{id,nama,no,jatuh_tempo,sisa_cents}]; `budget_warnings` [{nama,limit_cents,terpakai_cents}]; `goals` [{id,nama,target_cents,terkumpul_cents}]; `recent_tx` [{id,kind,tanggal,jumlah_cents,nama_akun,catatan}] |
| `akun.html` | `akun` [{id,nama,saldo_cents}]; `mutasi` [{tanggal,kind,jumlah_cents,catatan,nama_akun}] |
| `transaksi.html` | `transaksi` [{id,kind,tanggal,jumlah_cents,nama_akun,nama_tujuan,kategori,catatan}]; `akun` [{id,nama,saldo_cents}]; `kategori` [{id,nama}] |
| `cicilan.html` | `loans` [{id,kode,nama,pokok_cents,tenor,sisa_cents,created_at}]; `installments` [{id,loan_id,nama_pinjaman,no,jatuh_tempo,jumlah_cents,paid_cents,status,lunas}] |
| `piutang.html` | `piutang` [{id,nama,jumlah_cents,dibayar_cents,status,jatuh_tempo,janji_kembali}] |
| `budget.html` | `budget` [{id,nama_kategori,warna,bulan,limit_cents,terpakai_cents}]; `kategori` [{id,nama,warna}] |
| `goals.html` | `goals` [{id,nama,target_cents,terkumpul_cents,target_tanggal,catatan,persen}] |
| `recurring.html` | `recurring` [{id,nama,kind,jumlah_cents,frekuensi,next_due_date,aktif,nama_akun}] |
| `laporan.html` | `ringkasan` {pemasukan_cents,pengeluaran_cents,net_cents}; `bulanan` [{bulan,label,pemasukan_cents,pengeluaran_cents}]; `kategori` [{nama,warna,jumlah_cents}] |
| `settings.html` | `settings` {gaji_cents}; `error`/`notice` opsional |

Semua field cents di atas dikirim sebagai angka mentah (i64), diformat di template dengan `|rupiah`.

## Route (per lane)
- `auth`: GET/POST `/auth/login`, GET/POST `/auth/register`, GET `/auth/logout`, GET `/auth/me`
- `dashboard`: GET `/`
- `accounts`: GET `/`, POST `/akun`, POST `/akun/:id/delete`, POST `/akun/:id/adjust`, GET `/akun/:id`
- `transactions`: GET `/`, POST `/transaksi`, POST `/transaksi/:id/delete`, GET `/transaksi/export.csv`
- `loans`: GET `/`, POST `/cicilan/loan`, POST `/cicilan/:id/pay`, POST `/cicilan/:id/delete`
- `receivables`: GET `/`, POST `/piutang`, POST `/piutang/:id/pay`, POST `/piutang/:id/delete`
- `budget`: GET `/`, POST `/budget`, POST `/budget/:id/delete`
- `goals`: GET `/`, POST `/goals`, POST `/goals/:id/topup`, POST `/goals/:id/delete`
- `recurring`: GET `/`, POST `/recurring`, POST `/recurring/:id/toggle`, POST `/recurring/:id/delete`
- `reports`: GET `/`, GET `/laporan/export.csv`
- `settings`: GET `/`, POST `/settings`

Catatan: karena `routes/` di-nest, GET `/` di tiap modul hanya reachable di prefix masing-masing;
dashboard yang melayani `/` adalah `dashboard::routes()`. Jangan mendaftarkan GET `/` duplikat di modul lain —
daftarkan GET `""` (root prefix) sebagai gantinya.
