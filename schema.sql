-- Kocek Rust — skema SQLite LOKAL.
-- Aturan: uang disimpan sebagai INTEGER cents (bukan float/Decimal), tanggal finance
-- disimpan sebagai 'YYYY-MM-DD' WIB, timestamp sebagai ISO-8601 UTC.
-- DB ini TIDAK boleh menunjuk ke Neon production.

PRAGMA foreign_keys = ON;
PRAGMA journal_mode = WAL;

CREATE TABLE IF NOT EXISTS users (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    email          TEXT NOT NULL UNIQUE COLLATE NOCASE,
    username       TEXT UNIQUE COLLATE NOCASE,
    password_hash  TEXT NOT NULL,
    created_at     TEXT NOT NULL
);

-- Mode Couple: ruang keuangan bersama terisolasi penuh dari dompet pribadi masing-masing.
CREATE TABLE IF NOT EXISTS couple_spaces (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    ledger_user_id  INTEGER NOT NULL UNIQUE REFERENCES users(id) ON DELETE CASCADE,
    nama            TEXT NOT NULL DEFAULT 'Dompet Bersama',
    invite_code     TEXT UNIQUE,
    invite_expires  TEXT,
    created_by      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS couple_members (
    space_id   INTEGER NOT NULL REFERENCES couple_spaces(id) ON DELETE CASCADE,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role       TEXT NOT NULL DEFAULT 'member' CHECK (role IN ('owner','member')),
    joined_at  TEXT NOT NULL,
    PRIMARY KEY (space_id, user_id)
);
CREATE INDEX IF NOT EXISTS idx_couple_member_user ON couple_members(user_id);

-- Session disimpan di DB supaya bisa di-revoke (perbaikan dari JWT stateless lama).
CREATE TABLE IF NOT EXISTS sessions (
    token            TEXT PRIMARY KEY,
    user_id          INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    active_space_id  INTEGER REFERENCES couple_spaces(id) ON DELETE SET NULL,
    expires_at       TEXT NOT NULL,
    created_at       TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_sessions_user ON sessions(user_id);

CREATE TABLE IF NOT EXISTS accounts (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    nama          TEXT NOT NULL,
    saldo_cents   INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL,
    UNIQUE (user_id, nama)
);
CREATE INDEX IF NOT EXISTS idx_accounts_user ON accounts(user_id);

CREATE TABLE IF NOT EXISTS categories (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id   INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    nama      TEXT NOT NULL,
    warna     TEXT NOT NULL DEFAULT '#6366f1',
    kind      TEXT NOT NULL DEFAULT 'pengeluaran',
    bucket    TEXT NOT NULL DEFAULT 'kebutuhan' CHECK (bucket IN ('kebutuhan','keinginan','tabungan')),
    UNIQUE (user_id, nama, kind)
);

-- kind: pemasukan | pengeluaran | transfer | penyesuaian
-- jumlah_cents selalu POSITIF. Arah ditentukan oleh kind.
-- penyesuaian: jumlah_cents = selisih bertanda (boleh negatif).
CREATE TABLE IF NOT EXISTS transactions (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id          INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind             TEXT NOT NULL CHECK (kind IN ('pemasukan','pengeluaran','transfer','penyesuaian')),
    tanggal          TEXT NOT NULL,                 -- YYYY-MM-DD (WIB)
    jumlah_cents     INTEGER NOT NULL,
    akun_id          INTEGER NOT NULL REFERENCES accounts(id),
    akun_tujuan_id   INTEGER REFERENCES accounts(id),
    kategori_id      INTEGER REFERENCES categories(id),
    catatan          TEXT NOT NULL DEFAULT '',
    ref_key          TEXT,                          -- idempotency key dari client
    created_at       TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_tx_user_tanggal ON transactions(user_id, tanggal);
CREATE INDEX IF NOT EXISTS idx_tx_user_kind ON transactions(user_id, kind);
CREATE UNIQUE INDEX IF NOT EXISTS idx_tx_ref ON transactions(user_id, ref_key) WHERE ref_key IS NOT NULL;

-- Idempotency: mencegah double-write saat replay offline / retry jaringan.
CREATE TABLE IF NOT EXISTS request_keys (
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    req_key     TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    PRIMARY KEY (user_id, req_key)
);

CREATE TABLE IF NOT EXISTS audit_logs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    aksi        TEXT NOT NULL,
    entitas     TEXT NOT NULL,
    entitas_id  INTEGER,
    detail      TEXT NOT NULL DEFAULT '{}',
    created_at  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_audit_user ON audit_logs(user_id, created_at);

-- Utang: status CICILAN diturunkan dari paid_cents, TIDAK disimpan mentah.
CREATE TABLE IF NOT EXISTS loans (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id          INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kode             TEXT NOT NULL,
    nama             TEXT NOT NULL,
    pokok_cents      INTEGER NOT NULL,
    tenor            INTEGER NOT NULL CHECK (tenor BETWEEN 1 AND 600),
    tanggal_mulai    TEXT NOT NULL,
    catatan          TEXT NOT NULL DEFAULT '',
    created_at       TEXT NOT NULL,
    UNIQUE (user_id, kode)
);

CREATE TABLE IF NOT EXISTS installments (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id        INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    loan_id        INTEGER NOT NULL REFERENCES loans(id) ON DELETE CASCADE,
    no             INTEGER NOT NULL,
    jatuh_tempo    TEXT NOT NULL,
    jumlah_cents   INTEGER NOT NULL CHECK (jumlah_cents > 0),
    paid_cents     INTEGER NOT NULL DEFAULT 0,
    UNIQUE (loan_id, no)
);
CREATE INDEX IF NOT EXISTS idx_installments_user ON installments(user_id, jatuh_tempo);

CREATE TABLE IF NOT EXISTS payments (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id         INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    installment_id  INTEGER NOT NULL REFERENCES installments(id) ON DELETE CASCADE,
    jumlah_cents    INTEGER NOT NULL CHECK (jumlah_cents > 0),
    dibayar_at      TEXT NOT NULL,
    catatan         TEXT NOT NULL DEFAULT '',
    created_at      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_payments_user ON payments(user_id, dibayar_at);

CREATE TABLE IF NOT EXISTS receivables (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id         INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    nama            TEXT NOT NULL,
    jumlah_cents    INTEGER NOT NULL CHECK (jumlah_cents > 0),
    dibayar_cents   INTEGER NOT NULL DEFAULT 0,
    jatuh_tempo     TEXT,
    janji_kembali   TEXT,
    catatan         TEXT NOT NULL DEFAULT '',
    created_at      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_receivables_user ON receivables(user_id);

CREATE TABLE IF NOT EXISTS budgets (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kategori_id   INTEGER NOT NULL REFERENCES categories(id) ON DELETE CASCADE,
    bulan         TEXT NOT NULL,                    -- YYYY-MM (WIB)
    limit_cents   INTEGER NOT NULL CHECK (limit_cents >= 0),
    UNIQUE (user_id, kategori_id, bulan)
);

CREATE TABLE IF NOT EXISTS goals (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id        INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    nama           TEXT NOT NULL,
    target_cents   INTEGER NOT NULL CHECK (target_cents > 0),
    terkumpul_cents INTEGER NOT NULL DEFAULT 0,
    target_tanggal TEXT,
    catatan        TEXT NOT NULL DEFAULT '',
    created_at     TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_goals_user ON goals(user_id);

CREATE TABLE IF NOT EXISTS recurring (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    nama          TEXT NOT NULL,
    kind          TEXT NOT NULL CHECK (kind IN ('pemasukan','pengeluaran')),
    jumlah_cents  INTEGER NOT NULL CHECK (jumlah_cents > 0),
    akun_id       INTEGER NOT NULL REFERENCES accounts(id),
    kategori_id   INTEGER REFERENCES categories(id),
    frekuensi     TEXT NOT NULL DEFAULT 'bulanan',
    next_due_date TEXT NOT NULL,
    aktif         INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX IF NOT EXISTS idx_recurring_due ON recurring(next_due_date, aktif);

CREATE TABLE IF NOT EXISTS settings (
    user_id  INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kunci    TEXT NOT NULL,
    nilai    TEXT NOT NULL,
    PRIMARY KEY (user_id, kunci)
);

CREATE TABLE IF NOT EXISTS ai_messages (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role        TEXT NOT NULL CHECK (role IN ('user','assistant')),
    content     TEXT NOT NULL,
    draft_json  TEXT,
    created_at  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_ai_msg_user ON ai_messages(user_id, id);

CREATE TABLE IF NOT EXISTS inbox_drafts (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id         INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    source          TEXT NOT NULL DEFAULT 'iPhone',
    raw_text        TEXT NOT NULL,
    kind            TEXT NOT NULL CHECK (kind IN ('pemasukan','pengeluaran','transfer')),
    tanggal         TEXT NOT NULL,
    jumlah_cents    INTEGER NOT NULL,
    akun_id         INTEGER REFERENCES accounts(id) ON DELETE SET NULL,
    akun_tujuan_id  INTEGER REFERENCES accounts(id) ON DELETE SET NULL,
    kategori_id     INTEGER REFERENCES categories(id) ON DELETE SET NULL,
    catatan         TEXT NOT NULL DEFAULT '',
    created_at      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_inbox_user ON inbox_drafts(user_id, id DESC);
