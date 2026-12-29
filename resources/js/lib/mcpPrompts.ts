/**
 * Site-identified copyable MCP prompt builders (`T10.5`).
 *
 * Every prompt is prefixed with the project's brand name and clean active site URL (when
 * available) so editors switching between multiple Stoke workspaces in Claude Desktop,
 * Cursor, or CLI coding agents never target the wrong site.
 */

import type { SharedSite } from '@/types/inertia';

export interface McpPromptSiteIdentity {
    brandName?: string | null;
    siteUrl?: string | null;
}

export interface AltTextMcpPromptOptions extends McpPromptSiteIdentity {
    folder?: string | null;
    assetPath?: string | null;
    language?: string | null;
}

export interface TranslateLocalesMcpPromptOptions extends McpPromptSiteIdentity {
    entryId?: string | null;
    entryIds?: readonly string[] | null;
    collection?: string | null;
    sourceSite?: string | null;
    targetSites?: readonly string[] | string | null;
}

export interface FillSeoMcpPromptOptions extends McpPromptSiteIdentity {
    entryId?: string | null;
    entryIds?: readonly string[] | null;
    collection?: string | null;
    site?: string | null;
}

function sanitizePromptValue(value: string | null | undefined): string {
    if (!value) return '';
    return value
        .replace(/[\r\n\t]+/g, ' ')
        // eslint-disable-next-line no-control-regex
        .replace(/[\u0000-\u001f\u007f]/g, '')
        .replace(/[\u200e\u200f\u202a-\u202e\u2066-\u2069]/g, '')
        .replace(/[`"]/g, "'")
        .replace(/\s+/g, ' ')
        .trim();
}

/**
 * Normalizes a raw site URL or bare domain into a clean display URL (no trailing slash,
 * no embedded credentials, query string, or fragment), rejecting non-`http:`/`https:` schemes
 * or empty hostnames and returning `null` when unavailable or invalid.
 */
export function normalizeSiteUrl(siteUrl?: string | null): string | null {
    const raw = sanitizePromptValue(siteUrl);
    if (!raw || /\s/.test(raw)) return null;

    const hasHttpScheme = /^https?:\/\//i.test(raw);
    if (!hasHttpScheme) {
        if (raw.startsWith('/')) return null;
        const looksLikeHostPort =
            /^(?:localhost|127\.0\.0\.1|\[::1\]|[a-z0-9.-]+):\d+(?:\/|\?|#|$)/i.test(raw);
        if (/^[a-z][a-z0-9+.-]*:/i.test(raw) && !looksLikeHostPort) {
            return null;
        }
    }

    const isLocal = /^(?:localhost|127\.0\.0\.1|\[::1\])(?::\d+)?(?:\/|\?|#|$)/i.test(raw);
    const candidate = hasHttpScheme ? raw : `${isLocal ? 'http' : 'https'}://${raw}`;

    let parsed: URL;
    try {
        parsed = new URL(candidate);
    } catch {
        return null;
    }

    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
        return null;
    }
    if (!parsed.hostname) {
        return null;
    }

    parsed.username = '';
    parsed.password = '';
    parsed.search = '';
    parsed.hash = '';

    const cleanPath = parsed.pathname.replace(/\/+$/, '');
    return `${parsed.origin}${cleanPath}`;
}

/**
 * Derives a clean display URL from a Stoke `SharedSite` record (`domain` + optional non-root
 * `urlPrefix`), stripping any query string or hash and returning `null` when unavailable.
 */
export function resolveSiteDisplayUrl(
    site?: Pick<SharedSite, 'domain' | 'urlPrefix'> | null,
): string | null {
    const base = normalizeSiteUrl(site?.domain);
    if (!base) return null;
    const rawPrefix = sanitizePromptValue(site?.urlPrefix);
    const prefix = rawPrefix.split(/[?#]/, 1)[0]?.trim() ?? '';
    if (!prefix || prefix === '/') {
        return base;
    }
    const cleanPrefix = prefix.startsWith('/')
        ? prefix.replace(/\/+$/, '')
        : `/${prefix.replace(/\/+$/, '')}`;
    if (!cleanPrefix || base.endsWith(cleanPrefix)) {
        return base;
    }
    return normalizeSiteUrl(`${base}${cleanPrefix}`);
}

function buildSitePrefix(brandName?: string | null, siteUrl?: string | null): string {
    const cleanBrand = sanitizePromptValue(brandName);
    const cleanUrl = normalizeSiteUrl(siteUrl);
    if (cleanBrand && cleanUrl) {
        return `On ${cleanBrand} (${cleanUrl}), `;
    }
    if (cleanBrand) {
        return `On ${cleanBrand}, `;
    }
    if (cleanUrl) {
        return `On ${cleanUrl}, `;
    }
    return '';
}

function collectUniqueIds(
    entryId?: string | null,
    entryIds?: readonly string[] | null,
): string[] {
    const single = sanitizePromptValue(entryId);
    if (single) return [single];
    if (!entryIds || entryIds.length === 0) return [];
    const seen = new Set<string>();
    const out: string[] = [];
    for (const raw of entryIds) {
        const clean = sanitizePromptValue(raw);
        if (clean && !seen.has(clean)) {
            seen.add(clean);
            out.push(clean);
        }
    }
    return out;
}

function normalizeTargetSites(targetSites?: readonly string[] | string | null): string[] {
    const rawList =
        typeof targetSites === 'string'
            ? targetSites.split(',')
            : Array.isArray(targetSites)
              ? targetSites
              : [];
    const seen = new Set<string>();
    const out: string[] = [];
    for (const item of rawList) {
        const clean = sanitizePromptValue(item);
        if (clean && !seen.has(clean)) {
            seen.add(clean);
            out.push(clean);
        }
    }
    return out;
}

/**
 * Builds a copyable MCP prompt for generating missing asset alt text via `generate_alt_text`
 * (folder/library scope) or `update_asset_meta` (single selected asset).
 */
export function buildAltTextMcpPrompt({
    brandName,
    siteUrl,
    folder,
    assetPath,
    language,
}: AltTextMcpPromptOptions): string {
    const prefix = buildSitePrefix(brandName, siteUrl);
    const cleanAssetPath = sanitizePromptValue(assetPath);
    const cleanLang = sanitizePromptValue(language);

    if (cleanAssetPath) {
        const verb = prefix ? 'inspect' : 'Inspect';
        const localeClause = cleanLang ? ` in locale "${cleanLang}"` : '';
        return `${prefix}${verb} the Stoke asset "${cleanAssetPath}", write concise accessible alt text${localeClause}, and save it using the Stoke MCP tool \`update_asset_meta\` with path="${cleanAssetPath}".`;
    }

    const cleanFolder = sanitizePromptValue(folder);
    const args: string[] = [];
    if (cleanFolder && cleanFolder !== 'public/assets') {
        args.push(`folder="${cleanFolder}"`);
    }
    if (cleanLang) {
        args.push(`locale="${cleanLang}"`);
    }
    const argsClause = args.length > 0 ? ` with ${args.join(', ')}` : '';
    const verb = prefix ? 'run' : 'Run';

    return `${prefix}${verb} the Stoke MCP prompt \`generate_alt_text\`${argsClause}, and save each proposed alt text via \`update_asset_meta\`.`;
}

/**
 * Builds a copyable MCP prompt targeting Stoke's `translate_missing_locales` prompt with
 * exact arguments (`entry_id`, `collection`, `source_site`, `target_sites`).
 */
export function buildTranslateLocalesMcpPrompt({
    brandName,
    siteUrl,
    entryId,
    entryIds,
    collection,
    sourceSite,
    targetSites,
}: TranslateLocalesMcpPromptOptions): string {
    const prefix = buildSitePrefix(brandName, siteUrl);
    const ids = collectUniqueIds(entryId, entryIds);
    const cleanCollection = sanitizePromptValue(collection);
    const cleanSourceSite = sanitizePromptValue(sourceSite);
    const targets = normalizeTargetSites(targetSites);

    const args: string[] = [];
    if (ids.length === 1) {
        args.push(`entry_id="${ids[0]}"`);
    }
    if (cleanCollection) {
        args.push(`collection="${cleanCollection}"`);
    }
    if (cleanSourceSite) {
        args.push(`source_site="${cleanSourceSite}"`);
    }
    if (targets.length > 0) {
        args.push(`target_sites="${targets.join(',')}"`);
    }

    const argsClause = args.length > 0 ? ` with ${args.join(', ')}` : '';
    const focusClause = ids.length > 1 ? ` (focusing on entry IDs: ${ids.join(', ')})` : '';
    const verb = prefix ? 'run' : 'Run';

    return `${prefix}${verb} the Stoke MCP prompt \`translate_missing_locales\`${argsClause}${focusClause}, and save translated drafts via \`upsert_entry\`.`;
}

/**
 * Builds a copyable MCP prompt targeting Stoke's `fill_seo_metadata` prompt with exact
 * arguments (`collection`, `entry_id`, `site`).
 */
export function buildFillSeoMcpPrompt({
    brandName,
    siteUrl,
    entryId,
    entryIds,
    collection,
    site,
}: FillSeoMcpPromptOptions): string {
    const prefix = buildSitePrefix(brandName, siteUrl);
    const ids = collectUniqueIds(entryId, entryIds);
    const cleanCollection = sanitizePromptValue(collection);
    const cleanSite = sanitizePromptValue(site);

    const args: string[] = [];
    if (cleanCollection) {
        args.push(`collection="${cleanCollection}"`);
    }
    if (ids.length === 1) {
        args.push(`entry_id="${ids[0]}"`);
    }
    if (cleanSite) {
        args.push(`site="${cleanSite}"`);
    }

    const argsClause = args.length > 0 ? ` with ${args.join(', ')}` : '';
    const focusClause = ids.length > 1 ? ` (focusing on entry IDs: ${ids.join(', ')})` : '';
    const verb = prefix ? 'run' : 'Run';

    return `${prefix}${verb} the Stoke MCP prompt \`fill_seo_metadata\`${argsClause}${focusClause}, and save updates via \`upsert_entry\`.`;
}
