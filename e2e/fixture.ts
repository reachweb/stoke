import { readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';

/** Shared settings for the throwaway site booted by `scripts/e2e-serve.sh`. */
export const E2E_PORT = Number(process.env.STOKE_E2E_PORT ?? 8799);
export const E2E_BASE_URL = `http://127.0.0.1:${E2E_PORT}`;
export const E2E_SITE_DIR =
    process.env.STOKE_E2E_DIR ?? path.join(tmpdir(), `stoke-e2e-${E2E_PORT}`);

export const ADMIN = {
    name: 'Theo Brennan',
    email: 'theo@fieldnotes.test',
    password: 'e2e-passphrase-123',
} as const;

export const AUTH_STATE = path.join(import.meta.dirname, '.auth', 'admin.json');

/** Seeded `editorial` preset content. */
export const WELCOME_ENTRY = {
    id: '01JFA000000000000000000010',
    title: 'Welcome to Stoke CMS',
    file: 'content/collections/articles/2025-01-15.welcome-to-stoke.md',
} as const;

export const MODELING_ENTRY = {
    id: '01JFA000000000000000000011',
    title: 'Modeling Content with YAML Blueprints',
} as const;

export const MAIN_NAV_FILE = 'content/trees/navigations/main.yaml';

export function siteFile(relative: string): string {
    return readFileSync(path.join(E2E_SITE_DIR, relative), 'utf8');
}

export function sitePath(relative: string): string {
    return path.join(E2E_SITE_DIR, relative);
}
