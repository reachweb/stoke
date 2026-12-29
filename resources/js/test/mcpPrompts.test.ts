import { describe, expect, it } from 'vitest';
import {
    buildAltTextMcpPrompt,
    buildFillSeoMcpPrompt,
    buildTranslateLocalesMcpPrompt,
    normalizeSiteUrl,
    resolveSiteDisplayUrl,
} from '@/lib/mcpPrompts';

describe('T10.5 mcpPrompts site-identified MCP prompt helpers', () => {
    it('normalizes site URLs and resolves SharedSite display URLs cleanly', () => {
        expect(normalizeSiteUrl('https://fieldnotes.dev/')).toBe('https://fieldnotes.dev');
        expect(normalizeSiteUrl('http://fieldnotes.test/blog///')).toBe(
            'http://fieldnotes.test/blog',
        );
        expect(normalizeSiteUrl('fieldnotes.dev')).toBe('https://fieldnotes.dev');
        expect(normalizeSiteUrl('localhost:3000/')).toBe('http://localhost:3000');
        expect(normalizeSiteUrl('127.0.0.1:8080')).toBe('http://127.0.0.1:8080');
        expect(normalizeSiteUrl('   ')).toBeNull();
        expect(normalizeSiteUrl(null)).toBeNull();

        expect(resolveSiteDisplayUrl({ domain: 'fieldnotes.dev', urlPrefix: '/' })).toBe(
            'https://fieldnotes.dev',
        );
        expect(resolveSiteDisplayUrl({ domain: 'fieldnotes.dev', urlPrefix: '/fr/' })).toBe(
            'https://fieldnotes.dev/fr',
        );
        expect(resolveSiteDisplayUrl({ domain: 'fieldnotes.dev', urlPrefix: 'de' })).toBe(
            'https://fieldnotes.dev/de',
        );
        expect(resolveSiteDisplayUrl({ domain: 'fieldnotes.dev/fr', urlPrefix: '/fr' })).toBe(
            'https://fieldnotes.dev/fr',
        );
        expect(resolveSiteDisplayUrl({ domain: '', urlPrefix: '/' })).toBeNull();
        expect(resolveSiteDisplayUrl(null)).toBeNull();
    });

    it('builds alt-text MCP prompts for folder scans and single selected assets with site identity', () => {
        expect(
            buildAltTextMcpPrompt({
                brandName: 'Fieldnotes Journal',
                siteUrl: 'https://fieldnotes.dev/',
                folder: 'images/2026',
                language: 'en',
            }),
        ).toBe(
            'On Fieldnotes Journal (https://fieldnotes.dev), run the Stoke MCP prompt `generate_alt_text` with folder="images/2026", locale="en", and save each proposed alt text via `update_asset_meta`.',
        );

        // Cleanly omits URL when unavailable and skips default root label `public/assets`
        expect(
            buildAltTextMcpPrompt({
                brandName: 'Fieldnotes Journal',
                siteUrl: null,
                folder: 'public/assets',
                language: 'fr',
            }),
        ).toBe(
            'On Fieldnotes Journal, run the Stoke MCP prompt `generate_alt_text` with locale="fr", and save each proposed alt text via `update_asset_meta`.',
        );

        // URL only without brand name, and no prefix at all
        expect(
            buildAltTextMcpPrompt({
                siteUrl: 'fieldnotes.dev',
            }),
        ).toBe(
            'On https://fieldnotes.dev, run the Stoke MCP prompt `generate_alt_text`, and save each proposed alt text via `update_asset_meta`.',
        );
        expect(buildAltTextMcpPrompt({})).toBe(
            'Run the Stoke MCP prompt `generate_alt_text`, and save each proposed alt text via `update_asset_meta`.',
        );

        // Single selected asset targets `update_asset_meta` directly
        expect(
            buildAltTextMcpPrompt({
                brandName: 'Fieldnotes Journal',
                siteUrl: 'https://fieldnotes.dev',
                assetPath: 'stories/morning-light.jpg',
                language: 'en',
            }),
        ).toBe(
            'On Fieldnotes Journal (https://fieldnotes.dev), inspect the Stoke asset "stories/morning-light.jpg", write concise accessible alt text in locale "en", and save it using the Stoke MCP tool `update_asset_meta` with path="stories/morning-light.jpg".',
        );

        expect(
            buildAltTextMcpPrompt({
                assetPath: 'stories/desk.jpg',
            }),
        ).toBe(
            'Inspect the Stoke asset "stories/desk.jpg", write concise accessible alt text, and save it using the Stoke MCP tool `update_asset_meta` with path="stories/desk.jpg".',
        );
    });

    it('builds translate_missing_locales prompts for single and multi-selected entries', () => {
        expect(
            buildTranslateLocalesMcpPrompt({
                brandName: 'Fieldnotes Journal',
                siteUrl: 'https://fieldnotes.dev',
                entryId: '01J1',
                collection: 'articles',
                sourceSite: 'default',
                targetSites: ['fr', 'de', 'fr'],
            }),
        ).toBe(
            'On Fieldnotes Journal (https://fieldnotes.dev), run the Stoke MCP prompt `translate_missing_locales` with entry_id="01J1", collection="articles", source_site="default", target_sites="fr,de", and save translated drafts via `upsert_entry`.',
        );

        expect(
            buildTranslateLocalesMcpPrompt({
                brandName: 'Fieldnotes Journal',
                entryIds: ['e1', 'e2', 'e1'],
                collection: 'articles',
                sourceSite: 'default',
                targetSites: 'fr, de',
            }),
        ).toBe(
            'On Fieldnotes Journal, run the Stoke MCP prompt `translate_missing_locales` with collection="articles", source_site="default", target_sites="fr,de" (focusing on entry IDs: e1, e2), and save translated drafts via `upsert_entry`.',
        );

        expect(
            buildTranslateLocalesMcpPrompt({
                entryIds: ['only-one'],
                collection: 'docs',
            }),
        ).toBe(
            'Run the Stoke MCP prompt `translate_missing_locales` with entry_id="only-one", collection="docs", and save translated drafts via `upsert_entry`.',
        );
    });

    it('builds fill_seo_metadata prompts for single and multi-selected entries and sanitizes quotes/newlines', () => {
        expect(
            buildFillSeoMcpPrompt({
                brandName: 'Fieldnotes "Journal"\nStudio',
                siteUrl: 'https://fieldnotes.dev',
                entryId: '01JSEO',
                collection: 'articles',
                site: 'default',
            }),
        ).toBe(
            'On Fieldnotes \'Journal\' Studio (https://fieldnotes.dev), run the Stoke MCP prompt `fill_seo_metadata` with collection="articles", entry_id="01JSEO", site="default", and save updates via `upsert_entry`.',
        );

        expect(
            buildFillSeoMcpPrompt({
                brandName: 'Fieldnotes',
                siteUrl: null,
                entryIds: ['e1', 'e2'],
                collection: 'articles',
                site: 'fr',
            }),
        ).toBe(
            'On Fieldnotes, run the Stoke MCP prompt `fill_seo_metadata` with collection="articles", site="fr" (focusing on entry IDs: e1, e2), and save updates via `upsert_entry`.',
        );

        expect(buildFillSeoMcpPrompt({})).toBe(
            'Run the Stoke MCP prompt `fill_seo_metadata`, and save updates via `upsert_entry`.',
        );
    });

    it('strips embedded credentials, query strings, hashes, rejects unsafe schemes, and strips backticks, control chars, and bidi overrides', () => {
        expect(
            normalizeSiteUrl('https://alice:s3cr3t@fieldnotes.dev/docs/?token=abc#section'),
        ).toBe('https://fieldnotes.dev/docs');
        expect(normalizeSiteUrl('http://user:pass@localhost:3000/app?debug=1#top')).toBe(
            'http://localhost:3000/app',
        );
        expect(normalizeSiteUrl('javascript:alert(1)')).toBeNull();
        expect(normalizeSiteUrl('JAVASCRIPT:void(0)')).toBeNull();
        expect(normalizeSiteUrl('data:text/html,<script>alert(1)</script>')).toBeNull();
        expect(normalizeSiteUrl('ftp://files.fieldnotes.dev/assets')).toBeNull();
        expect(normalizeSiteUrl('file:///etc/passwd')).toBeNull();
        expect(normalizeSiteUrl('https://')).toBeNull();
        expect(normalizeSiteUrl('/relative-only')).toBeNull();
        expect(normalizeSiteUrl('https://fieldnotes.dev/has spaces')).toBeNull();

        expect(
            resolveSiteDisplayUrl({
                domain: 'https://bot:pw@fieldnotes.dev/?secret=1#hash',
                urlPrefix: '/fr/?utm_source=email#hero',
            }),
        ).toBe('https://fieldnotes.dev/fr');

        expect(
            buildAltTextMcpPrompt({
                brandName: 'Fieldnotes `Journal` \u202eEvil\u202c\u0007   Studio',
                siteUrl: 'https://user:pass@fieldnotes.dev/blog?key=123#frag',
                folder: 'images/`2026`\u200f/\u2066drafts\u2069',
                language: 'en\u0000',
            }),
        ).toBe(
            "On Fieldnotes 'Journal' Evil Studio (https://fieldnotes.dev/blog), run the Stoke MCP prompt `generate_alt_text` with folder=\"images/'2026'/drafts\", locale=\"en\", and save each proposed alt text via `update_asset_meta`.",
        );
    });
});
