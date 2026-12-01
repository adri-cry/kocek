# Arah Desain Kocek Rust

Dashboard keuangan gelap, tenang, dan presisi. Kanvas arang pekat, permukaan arang sedikit lebih terang, aksen hijau limau untuk kondisi positif atau aktif, dan merah karang hangat untuk kondisi negatif, pengeluaran, dan jatuh tempo.

## Identitas

Kocek adalah pencatat keuangan pribadi: akun dan saldo, transaksi harian, cicilan, piutang, anggaran, tujuan, dan jadwal berulang. Antarmukanya memakai huruf sans-serif untuk teks UI dan angka monospace tabular untuk semua nominal, tanggal, dan persentase. Wordmark berupa teks biasa `kocek`, tanpa lambang atau glif dekoratif.

- **R-21, alasan:** Pemilik produk secara eksplisit memilih arah gelap setelah menolak desain "buku kas kertas" yang terang. Ini bukan pilihan generik atau tren, melainkan keputusan owner, maka R-21 terpenuhi oleh pilihan eksplisit tersebut.
- **Dial, alasan:** ENERGY 3, RHYTHM 3, MOTION 2. Aksen limau memberi energi tegas pada aksi kilat, angka masuk, dan status aktif. Transisi bottom-sheet/modal halus (`cubic-bezier`), numpad kalkulator taktil, chip kategori pintar 1-ketuk, dan toast umpan balik instan dibuka untuk memangkas friksi pencatatan menjadi 3 detik sambil tetap menghormati `prefers-reduced-motion` dan kontras WCAG AA.

## Tipografi

- **UI dan judul:** sans-serif sistem (`ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, "Helvetica Neue", Arial, sans-serif`). Alasan: tanpa font eksternal atau CDN, tetap tajam di layar panjang.
- **Angka uang, tanggal, persentase:** monospace tabular (`ui-monospace, SFMono-Regular, "Cascadia Mono", "Roboto Mono", Menlo, Consolas, monospace`, `font-variant-numeric: tabular-nums`). Alasan: kolom nominal sejajar sehingga angka mudah dibaca dan dibandingkan.
- **Skala:** judul halaman `22px` sampai `26px`, judul kartu `15px` sampai `16px`, isi `13px` sampai `14px`. Alasan: cukup padat untuk dashboard tanpa menjadi berisik.

## Palet

| Peran | Warna | Alasan satu baris |
|---|---|---|
| Kanvas | `#0d100f` | Arang pekat, netral, tidak memantulkan cahaya. |
| Kanvas sekunder | `#121613` | Pemisah halus untuk panel formulir dan sisi auth. |
| Permukaan | `#181c1a` | Satu langkah lebih terang dari kanvas agar kartu terbaca sebagai bidang. |
| Permukaan 2 | `#1e2320` | Area formulir terselubung dan latar panel dalam. |
| Permukaan 3 | `#252b27` | Track grafik, progress, dan chip. |
| Permukaan 4 | `#2d342f` | Garis batas kuat dan permukaan terdalam yang masih dipakai teks. |
| Garis | `#2d342f` / `#3b443e` | Pemisah terstruktur tanpa bayangan tebal. |
| Tinta utama | `#eff3ed` | Teks terang dengan kontras tinggi di semua permukaan. |
| Tinta sekunder | `#c8d1c9` | Teks tabel dan label formulir. |
| Tinta redup | `#a3aea5` | Keterangan pendukung, masih lolos AA di permukaan terdalam. |
| Limau | `#c8f169` | Aksen untuk saldo positif, arus masuk, status aktif, dan aksi utama. |
| Limau lembut | `#222b19` | Latar chip dan status positif. |
| Karang | `#ff7a68` | Arus keluar, defisit, jatuh tempo, melebihi batas, dan hapus. |
| Karang lembut | `#2e1c19` | Latar chip dan status negatif. |
| Amber | `#f0b64b` | Peringatan anggaran dan pembayaran sebagian. |

### Kontras (WCAG AA, minimum 4,5:1 untuk teks kecil)

Diukur dengan rumus luminansi relatif WCAG 2.x pada seluruh pasangan teks dan permukaan yang dipakai. Nilai terburuk per warna teks:

| Teks | Permukaan terburuk | Rasio | Status |
|---|---|---|---|
| `#eff3ed` | `#2d342f` | 11,38:1 | Lolos |
| `#c8d1c9` | `#2d342f` | 8,16:1 | Lolos |
| `#a3aea5` | `#2d342f` | 5,57:1 | Lolos |
| `#c8f169` | `#2d342f` | 9,88:1 | Lolos |
| `#ff7a68` | `#2d342f` | 5,01:1 | Lolos |
| `#f0b64b` | `#2d342f` | 6,99:1 | Lolos |
| `#0d100f` di atas tombol `#c8f169` | `#c8f169` | 14,79:1 | Lolos |

Teks redup juga diuji di atas latar status: `#a3aea5` di `#2e1c19` = 7,06:1 dan di `#2c2417` = 6,67:1, keduanya lolos. Rasio paling sempit di seluruh sistem adalah 5,01:1 (karang di permukaan 4), masih di atas 4,5:1.

## Komposisi

- Sidebar kiri berisi blok profil di bagian atas (avatar inisial dari `user.nama`, nama, email), navigasi bergrup, dan tautan keluar nyata di bawah. Alasan: profil mudah ditemukan dan keluar tidak tersembunyi.
- Area utama: satu baris kartu ringkasan, grafik arus kas, donut kategori, daftar cicilan jatuh tempo, progres anggaran dan tujuan, lalu tabel transaksi terakhir. Alasan: urutan mengikuti alur baca dari ringkasan ke detail.
- Kartu Utama saldo dibedakan dari kartu statistik lewat ukuran angka dan tata letak, bukan lewat bayangan atau dekorasi. Alasan: hierarki tetap jelas tanpa gradien atau glow.
- Radius konsisten: `6px` untuk chip dan kontrol kecil, `10px` untuk tombol dan input, `14px` untuk kartu. Alasan: satu sistem sudut, tidak ada elemen pil di mana-mana.
- Grafik batang, donut, dan progress dirender dari data konteks backend. Alasan: tidak ada angka rekaan di tampilan.

## Interaksi dan Stabilitas

- Target sentuh minimal `44px` pada tombol, tautan, summary, input, dan tombol ikon, termasuk bottom-nav mobile. Alasan: mudah dipakai di perangkat kecil.
- `:focus-visible` memakai outline limau `2px` dengan offset `2px`. Alasan: fokus keyboard tetap terlihat; outline tidak dihapus tanpa pengganti.
- Tabel responsif bergulir di dalam `.table-scroll` pada layar sempit. Alasan: tidak ada overflow horizontal di level halaman.
- `prefers-reduced-motion` menonaktifkan transisi dan animasi. Alasan: menghormati preferensi pengguna.
- `app.js` tanpa framework menyimpan kunci idempotensi `ref_key` dan menyinkronkan input rupiah ke field cents tersembunyi. Alasan: dua perilaku ini penting untuk kebenaran data; sisanya disederhanakan.
- Semua teks antarmuka berbahasa Indonesia. Alasan: konsisten dengan kontrak dan pengguna.

## Yang Dibuang

Arah gelap ini menggantikan sepenuhnya "buku kas kertas" terang. Tidak dipakai: angka atau klaim rekaan, nav tanpa rute, foto profil buatan, lambang dekoratif, terminal palsu, glow, gradien radial atau orb, noise, glassmorphism atau `backdrop-filter`, grid background, panah dekoratif pada tombol dan tautan, tanda em dash, dan klaim penyimpanan yang tidak benar. Data tersimpan di berkas SQLite lokal di server, bukan di perangkat pengunjung. Alasan: mendaftar dan menyimpan data adalah fungsi nyata; sisanya kebisingan visual.
