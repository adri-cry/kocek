#!/usr/bin/env bash
set -euo pipefail
umask 077

DB_PATH="${KOCEK_DB:-/home/admin/Dokumen/Kocek/kocek.db}"
BACKUP_DIR="/home/admin/Dokumen/Kocek/backups"
mkdir -p "$BACKUP_DIR"

STAMP="$(TZ=Asia/Jakarta date +%Y-%m-%d_%H%M%S)"
DEST="$BACKUP_DIR/kocek-$STAMP.db"

# Online WAL-safe backup (tidak merusak DB walau Kocek sedang berjalan)
sqlite3 "$DB_PATH" ".backup '$DEST'"

# Simpan 14 backup terakhir
ls -1t "$BACKUP_DIR"/kocek-*.db 2>/dev/null | tail -n +15 | xargs -r rm -f
echo "Backup tersimpan: $DEST"
