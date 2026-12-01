#!/usr/bin/env bash
set -euo pipefail

ROOT="/home/admin/Dokumen/Kocek"
UNIT_DIR="$HOME/.config/systemd/user"

# Selalu pastikan binary release sinkron dengan kode terbaru (cargo inkremental, cepat jika sudah up-to-date).
cargo build --release --manifest-path "$ROOT/Cargo.toml"

if [[ -f "$ROOT/kocek.db" ]]; then
  chmod 600 "$ROOT/kocek.db"
fi

mkdir -p "$UNIT_DIR"
cp "$ROOT/deploy/kocek.service" "$UNIT_DIR/kocek.service"
cp "$ROOT/deploy/kocek-backup.service" "$UNIT_DIR/kocek-backup.service"
cp "$ROOT/deploy/kocek-backup.timer" "$UNIT_DIR/kocek-backup.timer"
chmod +x "$ROOT/deploy/backup-kocek.sh"

systemctl --user daemon-reload
systemctl --user enable kocek.service
systemctl --user restart kocek.service
systemctl --user enable --now kocek-backup.timer

# Tunggu server lokal siap
for _ in $(seq 1 20); do
  if curl -sf http://127.0.0.1:3000/health >/dev/null; then
    break
  fi
  sleep 0.25
done
curl -sf http://127.0.0.1:3000/health >/dev/null
echo "Kocek lokal sehat di http://127.0.0.1:3000"

# Aktifkan Tailscale Serve (HTTPS otomatis di tailnet)
if tailscale serve --bg http://127.0.0.1:3000; then
  echo "Tailscale Serve aktif:"
  tailscale serve status
else
  echo "Gagal set tailscale serve tanpa sudo, jalankan manual:"
  echo "  sudo tailscale serve --bg http://127.0.0.1:3000"
fi
