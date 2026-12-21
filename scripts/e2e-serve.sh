#!/usr/bin/env bash
# Boots a fresh, throwaway Stoke site for the Playwright end-to-end suite.
#
# Playwright's `webServer` runs this before any test: it scaffolds the
# `editorial` preset into STOKE_E2E_DIR, migrates SQLite, creates a
# super-admin, then execs `stoke serve` in the foreground so Playwright can
# own (and stop) the process.
#
# The binary must embed a current Control Panel build:
#   npm run build && cargo build --bin stoke
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
stoke_bin="${STOKE_BIN:-$repo_root/target/debug/stoke}"
site_dir="${STOKE_E2E_DIR:?STOKE_E2E_DIR must be set}"
port="${STOKE_E2E_PORT:?STOKE_E2E_PORT must be set}"
email="${STOKE_E2E_EMAIL:?STOKE_E2E_EMAIL must be set}"
password="${STOKE_E2E_PASSWORD:?STOKE_E2E_PASSWORD must be set}"

if [[ ! -x "$stoke_bin" ]]; then
    echo "e2e: stoke binary not found at $stoke_bin (run: npm run build && cargo build --bin stoke)" >&2
    exit 1
fi

# Refuse to wipe anything that is not clearly an e2e scratch directory.
case "$(basename "$site_dir")" in
    stoke-e2e-*) ;;
    *)
        echo "e2e: refusing to reset '$site_dir' (directory name must start with stoke-e2e-)" >&2
        exit 1
        ;;
esac

rm -rf "$site_dir"
mkdir -p "$site_dir"
cd "$site_dir"

"$stoke_bin" init --name "Fieldnotes" --preset editorial --frontend none -n >&2

# Point APP_URL at the e2e port so Origin/Host checks and absolute URLs line up.
tmp_env="$(mktemp)"
sed "s#^APP_URL=.*#APP_URL=http://127.0.0.1:${port}#" .env > "$tmp_env"
mv "$tmp_env" .env
chmod 600 .env

"$stoke_bin" migrate --force -n >&2
"$stoke_bin" user:create \
    --name "Theo Brennan" \
    --email "$email" \
    --password "$password" \
    --super -n >&2

exec "$stoke_bin" serve --host 127.0.0.1 --port "$port"
