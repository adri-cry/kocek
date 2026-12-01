# Kocek Rust

Rewrite full-stack aplikasi Fintrackadri (Next.js) dengan **Rust + Axum + sqlx + Tokio**, SQLite lokal. Nama baru: **Kocek**.
Berjalan di `127.0.0.1:3000` secara default. **Tidak memakai Neon production.**

## Kenapa desain ini

| Keputusan | Alasan |
|---|---|
| Uang = `i64` cents | Menghilangkan bug presisi `Decimal`/`Number` dan konkatenasi string di app lama. Format hanya di tampilan. |
| Tanggal finance `YYYY-MM-DD` WIB + timestamp UTC | `nowWIB()` sudah benar di app lama, tapi `format()` date-fns masih host-TZ-dependent. Di sini semua kunci tanggal dihitung eksplisit di `Asia/Jakarta`. |
| Session di DB, token di-hash SHA-256 | Bisa di-revoke (JWT lama tidak bisa), dan token mentah tidak tersimpan. |
| `request_keys` + `INSERT OR IGNORE` | Menutup bug duplikat transaksi saat retry/replay offline (idempotency key lama dikirim client tapi diabaikan server). |
| Status cicilan/piutang **diturunkan**, bukan disimpan | Mencegah status `LUNAS` dengan sisa > 0 dan drift `totalSisaUtang`. |
| `add_months_clamped` | Tanggal 29-31 tidak overflow saat generate tenor. |
| Tanpa JS framework/CDN | Cukup untuk lokal, offline, dan mengurangi surface bug. Grafik SVG dirender server. |

## Jalankan

```bash
rustup toolchain install stable   # kalau belum ada
source "$HOME/.cargo/env"

cd /home/admin/Dokumen/Kocek
cargo run
# buka http://127.0.0.1:3000
```

DB lokal `kocek.db` di folder ini adalah salinan konsisten dari
`/home/admin/Dokumen/Fintrackadri/fintrack-rust/kocek.db` (biarkan source tetap utuh).

Konfigurasi opsional lewat env:

- `KOCEK_DB` — path DB SQLite (default `kocek.db`, dibuat otomatis)
- `PORT` — port (default `3000`)
- `RUST_LOG` — level log (default `kocek=info`)

Reset lokal: `rm -f kocek.db*` lalu jalankan ulang. **Jangan** mengarahkan `KOCEK_DB` ke DB production.

## Test & verifikasi

```bash
cargo test          # helper WIB, format rupiah, constraint schema
cargo clippy --all-targets
```

## Struktur

```
src/
  main.rs        — server Axum, listener
  lib.rs         — modul publik (dipakai test)
  error.rs       — AppError + IntoResponse
  db.rs          — pool SQLite + migrasi schema.sql
  time.rs        — WIB, bulan, clamp tanggal
  auth.rs        — session hash, cookie, extractor CurrentUser
  state.rs       — AppState + loader template + filter Minijinja
  views.rs       — render, format rupiah
  routes/        — satu file per fitur (HTML + POST)
  services/      — ledger & utang (invariant terpusat)
templates/       — Minijinja, kontrak ada di CONTRACT.md
static/          — CSS design system, tanpa CDN
tests/core.rs    — test helper + integritas schema
schema.sql       — skema SQLite lokal
CONTRACT.md      — kontrak context template & route antar lane
```
