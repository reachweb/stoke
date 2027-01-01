import { describe, expect, it, vi } from 'vitest';
import {
    applyServerErrorsToForm,
    createBlueprintAjvResolver,
    createCspSafeValidator,
    flattenFormErrors,
    getStokeAjv,
} from '@/lib/blueprintResolver';
import { evaluateCondition, isFieldVisible, isTruthy, matchesValue } from '@/lib/conditions';
import type { ConditionContext, ResolvedFieldDef } from '@/types/blueprint';

describe('T4.6 conditions.ts — Rust ConditionExpr::evaluate_in parity', () => {
    it('enforces strict non-coercive truthiness matching Rust Value::is_truthy', () => {
        // Critical parity cases from R4.1 §3.3: "0" and "false" are non-empty strings => true
        expect(isTruthy('0')).toBe(true);
        expect(isTruthy('false')).toBe(true);
        expect(isTruthy('hello')).toBe(true);
        expect(isTruthy('')).toBe(false);
        // Rust `FieldValue::String(s) => !s.is_empty()` treats whitespace-only non-empty strings as true
        expect(isTruthy('   ')).toBe(true);

        expect(isTruthy(0)).toBe(false);
        expect(isTruthy(Number.NaN)).toBe(false);
        expect(isTruthy(1)).toBe(true);
        expect(isTruthy(-3.5)).toBe(true);

        expect(isTruthy(true)).toBe(true);
        expect(isTruthy(false)).toBe(false);
        expect(isTruthy(null)).toBe(false);
        expect(isTruthy(undefined)).toBe(false);

        expect(isTruthy([])).toBe(false);
        expect(isTruthy(['a'])).toBe(true);
        expect(isTruthy({})).toBe(false);
        expect(isTruthy({ a: 1 })).toBe(true);
    });

    it('enforces strict typed equality with RFC 3339 UTC timestamp normalization', () => {
        expect(matchesValue('42', 42)).toBe(false);
        expect(matchesValue(0, false)).toBe(false);
        expect(matchesValue(42, 42)).toBe(true);
        expect(matchesValue('warning', 'warning')).toBe(true);
        expect(matchesValue(['a', 'b'], ['a', 'b'])).toBe(true);
        expect(matchesValue(['a', 'b'], ['a', 'c'])).toBe(false);

        // RFC 3339 instant equivalence across timezone offsets
        expect(matchesValue('2026-01-06T09:00:00Z', '2026-01-06T11:00:00+02:00')).toBe(true);
        expect(matchesValue('2026-01-06T09:00:00Z', '2026-01-06T10:00:00Z')).toBe(false);
    });

    it('evaluates all 7 ConditionExpr variants with two-scope root vs local lookup', () => {
        const ctx: ConditionContext = {
            root: {
                kind: 'announcement',
                published: true,
                seo: { noindex: false },
            },
            local: {
                tone: 'warning',
                heading: 'Draft-Only Agent Policy',
                priority: 2,
            },
        };

        expect(evaluateCondition({ equals: { field: 'tone', value: 'warning' } }, ctx)).toBe(true);
        expect(evaluateCondition({ equals: { field: 'root.kind', value: 'announcement' } }, ctx)).toBe(true);
        expect(evaluateCondition({ equals: { field: 'root.seo.noindex', value: false } }, ctx)).toBe(true);
        expect(evaluateCondition({ not_equals: { field: 'tone', value: 'info' } }, ctx)).toBe(true);
        expect(evaluateCondition({ truthy: { field: 'heading' } }, ctx)).toBe(true);
        expect(evaluateCondition({ truthy: { field: 'missing' } }, ctx)).toBe(false);
        expect(evaluateCondition({ in: { field: 'priority', values: [1, 2, 3] } }, ctx)).toBe(true);
        expect(evaluateCondition({ in: { field: 'priority', values: ['2'] } }, ctx)).toBe(false);

        expect(
            evaluateCondition(
                {
                    all: {
                        conditions: [
                            { equals: { field: 'root.kind', value: 'announcement' } },
                            { equals: { field: 'tone', value: 'warning' } },
                        ],
                    },
                },
                ctx,
            ),
        ).toBe(true);

        expect(
            evaluateCondition(
                {
                    any: {
                        conditions: [
                            { equals: { field: 'tone', value: 'danger' } },
                            { truthy: { field: 'root.published' } },
                        ],
                    },
                },
                ctx,
            ),
        ).toBe(true);

        expect(
            evaluateCondition(
                { not: { equals: { field: 'tone', value: 'info' } } },
                ctx,
            ),
        ).toBe(true);
    });

    it('combines show_when and hide_when (supporting snake_case and camelCase DTO keys)', () => {
        const ctx: ConditionContext = {
            root: { mode: 'external', archived: false },
            local: { mode: 'external', archived: false },
        };

        const visibleField: ResolvedFieldDef = {
            handle: 'external_url',
            display: 'External URL',
            type: 'text',
            show_when: { equals: { field: 'mode', value: 'external' } },
            hide_when: { truthy: { field: 'archived' } },
        };
        expect(isFieldVisible(visibleField, ctx)).toBe(true);

        const hiddenByHideWhen: ResolvedFieldDef = {
            handle: 'draft_note',
            display: 'Draft Note',
            type: 'text',
            showWhen: { equals: { field: 'mode', value: 'external' } },
            hideWhen: { equals: { field: 'mode', value: 'external' } },
        };
        expect(isFieldVisible(hiddenByHideWhen, ctx)).toBe(false);
    });
});

describe('T4.6 blueprintResolver.ts — Draft 2020-12 AJV resolver & error mapping', () => {
    const fields: ResolvedFieldDef[] = [
        { handle: 'title', display: 'Title', type: 'text', required: true },
        { handle: 'tone', display: 'Tone', type: 'select' },
        {
            handle: 'warning_heading',
            display: 'Warning Heading',
            type: 'text',
            required: true,
            show_when: { equals: { field: 'tone', value: 'warning' } },
        },
        {
            handle: 'contact_email',
            display: 'Contact Email',
            type: 'text',
            required: false,
            validate: [{ rule: 'email' }],
        },
        { handle: 'publish_on', display: 'Publish On', type: 'date', required: false },
        { handle: 'accent', display: 'Accent', type: 'color', required: false },
        { handle: 'rating', display: 'Rating', type: 'number', required: false },
        {
            handle: 'seo',
            display: 'SEO',
            type: 'group',
            fields: [
                { handle: 'meta_title', display: 'Meta Title', type: 'text' },
                {
                    handle: 'override_reason',
                    display: 'Override Reason',
                    type: 'text',
                    required: true,
                    show_when: { equals: { field: 'root.tone', value: 'warning' } },
                },
            ],
        },
    ];

    // Mirrors Stoke's Draft 2020-12 JSON Schema output with nullable union types + all 5 x-stoke-* keywords
    const jsonSchema: Record<string, unknown> = {
        $schema: 'https://json-schema.org/draft/2020-12/schema',
        type: 'object',
        required: ['title'],
        properties: {
            title: {
                type: 'string',
                minLength: 1,
                'x-stoke-unique': true,
            },
            tone: {
                type: ['string', 'null'],
                enum: ['info', 'warning', null],
            },
            warning_heading: {
                type: ['string', 'null'],
                'x-stoke-conditional-required': true,
                'x-stoke-show-when': { equals: { field: 'tone', value: 'warning' } },
            },
            contact_email: {
                type: ['string', 'null'],
                format: 'email',
            },
            publish_on: {
                type: ['string', 'null'],
                format: 'date',
                'x-stoke-allowed-mimes': ['image/png'],
            },
            accent: {
                type: ['string', 'null'],
                pattern: '^#[0-9A-Fa-f]{6}$',
                'x-stoke-hide-when': { equals: { field: 'tone', value: 'hidden' } },
            },
            rating: {
                type: ['number', 'null'],
                minimum: 1,
                maximum: 5,
            },
            seo: {
                type: ['object', 'null'],
                properties: {
                    meta_title: { type: ['string', 'null'], maxLength: 60 },
                    override_reason: {
                        type: ['string', 'null'],
                        'x-stoke-conditional-required': true,
                    },
                },
            },
        },
    };

    it('compiles Draft 2020-12 schema with all 5 x-stoke-* keywords, normalizes cleared optionals, and prunes hidden fields', async () => {
        const resolver = createBlueprintAjvResolver(fields, jsonSchema, { validateSlug: true });

        const result = await resolver(
            {
                slug: 'zero-latency-rust',
                data: {
                    title: 'Zero-Latency Editorial Systems',
                    tone: 'info',
                    // Hidden field with empty value must be pruned & must NOT fail x-stoke-conditional-required
                    warning_heading: '',
                    // Cleared optional formatted scalars normalized to null
                    contact_email: '',
                    publish_on: '',
                    accent: '',
                    rating: Number.NaN,
                    seo: {
                        meta_title: 'Zero-Latency Systems',
                        override_reason: '',
                    },
                },
            },
            undefined,
            { fields: {}, shouldUseNativeValidation: false },
        );

        expect(result.errors).toEqual({});
        const outData = (result.values as { data: Record<string, unknown> }).data;
        expect(outData.warning_heading).toBeUndefined();
        expect(outData.contact_email).toBeNull();
        expect(outData.publish_on).toBeNull();
        expect(outData.accent).toBeNull();
        expect(outData.rating).toBeNull();
        expect((outData.seo as Record<string, unknown>).override_reason).toBeUndefined();
    });

    it('enforces x-stoke-conditional-required on visible top-level and group fields plus slug pattern', async () => {
        const resolver = createBlueprintAjvResolver(fields, jsonSchema, { validateSlug: true });

        const result = await resolver(
            {
                slug: 'Invalid Slug!',
                data: {
                    title: 'Hello',
                    tone: 'warning',
                    warning_heading: '',
                    contact_email: 'not-an-email',
                    seo: {
                        meta_title: 'A'.repeat(65),
                        override_reason: '',
                    },
                },
            },
            undefined,
            { fields: {}, shouldUseNativeValidation: false },
        );

        const flat = flattenFormErrors(result.errors);
        const paths = flat.map((e) => e.path);
        expect(paths).toContain('slug');
        expect(paths).toContain('data.warning_heading');
        expect(paths).toContain('data.contact_email');
        expect(paths).toContain('data.seo.meta_title');
        expect(paths).toContain('data.seo.override_reason');
    });

    it('hydrates dot-notation server errors via applyServerErrorsToForm and normalizes meta.slug', () => {
        const setError = vi.fn();
        const { firstErrorPath, count } = applyServerErrorsToForm(
            {
                'meta.slug': 'Slug "zero-js" is already used by an entry in Articles.',
                'data.seo.meta_title': ['Must be 60 characters or fewer.'],
                'data.blocks.1.cta_url': 'Must be a valid URL.',
            },
            setError,
        );

        expect(firstErrorPath).toBe('slug');
        expect(count).toBe(3);
        expect(setError).toHaveBeenCalledWith('slug', {
            type: 'server',
            message: 'Slug "zero-js" is already used by an entry in Articles.',
        });
        expect(setError).toHaveBeenCalledWith('data.seo.meta_title', {
            type: 'server',
            message: 'Must be 60 characters or fewer.',
        });
        expect(setError).toHaveBeenCalledWith('data.blocks.1.cta_url', {
            type: 'server',
            message: 'Must be a valid URL.',
        });
    });

    it('validates Draft 2020-12 schemas purely in JS without eval or unsafe-eval CSP dependencies', async () => {
        const resolver = createBlueprintAjvResolver(fields, jsonSchema, {
            validateSlug: true,
        });
        const invalid = await resolver(
            {
                slug: 'valid-slug',
                data: {
                    title: '',
                    tone: 'warning',
                    warning_heading: '',
                    contact_email: 'not-an-email',
                    seo: {
                        meta_title: 'X'.repeat(65),
                        override_reason: '',
                    },
                },
            },
            undefined,
            { fields: {}, shouldUseNativeValidation: false },
        );

        const paths = flattenFormErrors(invalid.errors).map((e) => e.path);
        expect(paths).toContain('data.title');
        expect(paths).toContain('data.warning_heading');
        expect(paths).toContain('data.contact_email');
        expect(paths).toContain('data.seo.meta_title');
        expect(paths).toContain('data.seo.override_reason');

        const direct = createCspSafeValidator(jsonSchema);
        expect(
            direct({
                title: 'Valid',
                tone: 'info',
                contact_email: 'team@fieldnotes.dev',
                publish_on: '2026-12-19',
                accent: '#1B1B1F',
                rating: 4,
                seo: { meta_title: 'Valid SEO title' },
            }),
        ).toBe(true);

        // Rejects calendar-overflow date that JS Date.parse() silently rolls over (2026-02-31)
        expect(
            direct({
                title: 'Valid',
                tone: 'info',
                publish_on: '2026-02-31',
            }),
        ).toBe(false);

        // Supports Blueprint regex patterns with escaped hyphens even under non-u fallback
        const hyphenPatternValidator = createCspSafeValidator({
            type: 'object',
            properties: {
                code: { type: 'string', pattern: '^[a-z\\-]+$' },
            },
        });
        expect(hyphenPatternValidator({ code: 'abc-def' })).toBe(true);
        expect(hyphenPatternValidator({ code: 'INVALID_123' })).toBe(false);

        // Guards against Object.prototype keys and supports multipleOf / items:false / additionalProperties:false
        const protoAndKeywordsValidator = createCspSafeValidator({
            type: 'object',
            required: ['toString'],
            additionalProperties: false,
            properties: {
                toString: { type: 'string' },
                stepped: { type: 'number', multipleOf: 0.5 },
                empty_list: { type: 'array', items: false },
            },
        });
        expect(protoAndKeywordsValidator({})).toBe(false);
        expect(protoAndKeywordsValidator({ toString: 'ok', stepped: 1.5, empty_list: [] })).toBe(true);
        expect(protoAndKeywordsValidator({ toString: 'ok', stepped: 1.3 })).toBe(false);
        expect(protoAndKeywordsValidator({ toString: 'ok', empty_list: ['x'] })).toBe(false);
        expect(protoAndKeywordsValidator({ toString: 'ok', extra: 1 })).toBe(false);

        // Overflowing multipleOf quotient must fail closed (never silently pass via NaN)
        const overflowMultipleValidator = createCspSafeValidator({
            type: 'object',
            properties: {
                huge: { type: 'number', multipleOf: 1e-300 },
            },
        });
        expect(overflowMultipleValidator({ huge: 1e308 })).toBe(false);
    });

    it('ranks oneOf branches by type and kind/type discriminator for Aesop, Replicator, and optional Link fields', async () => {
        const unionFields: ResolvedFieldDef[] = [
            {
                handle: 'body',
                display: 'Body',
                type: 'aesop',
                required: false,
                blocks: [
                    {
                        handle: 'callout',
                        title: 'Callout',
                        fields: [
                            { handle: 'heading', display: 'Heading', type: 'text', required: true },
                            { handle: 'copy', display: 'Copy', type: 'text', required: true },
                        ],
                    },
                    {
                        handle: 'divider',
                        title: 'Divider',
                        fields: [],
                    },
                ],
            },
            {
                handle: 'cta',
                display: 'CTA Link',
                type: 'link',
                required: false,
            },
            {
                handle: 'blocks',
                display: 'Blocks',
                type: 'replicator',
                required: false,
                blocks: [
                    {
                        handle: 'hero',
                        title: 'Hero',
                        fields: [
                            { handle: 'title', display: 'Hero Title', type: 'text', required: true },
                            { handle: 'subtitle', display: 'Hero Subtitle', type: 'text', required: true },
                        ],
                    },
                    {
                        handle: 'spacer',
                        title: 'Spacer',
                        fields: [],
                    },
                ],
            },
            {
                handle: 'toString',
                display: 'Proto Key',
                type: 'text',
                required: true,
                show_when: { equals: { field: 'cta', value: 'never_hidden' } },
            },
        ];

        const unionSchema: Record<string, unknown> = {
            type: 'object',
            properties: {
                body: {
                    oneOf: [
                        {
                            type: 'array',
                            items: {
                                oneOf: [
                                    {
                                        type: 'object',
                                        required: ['kind', 'node'],
                                        properties: {
                                            kind: { const: 'prose' },
                                            node: { type: 'object' },
                                        },
                                    },
                                    {
                                        type: 'object',
                                        required: ['kind', 'id', 'type', 'values'],
                                        properties: {
                                            kind: { const: 'set' },
                                            id: { type: 'string', minLength: 1 },
                                            type: { const: 'callout' },
                                            values: {
                                                type: 'object',
                                                required: ['heading', 'copy'],
                                                properties: {
                                                    heading: { type: 'string', minLength: 1 },
                                                    copy: { type: 'string', minLength: 1 },
                                                },
                                            },
                                        },
                                    },
                                    {
                                        type: 'object',
                                        required: ['kind', 'id', 'type', 'values'],
                                        properties: {
                                            kind: { const: 'set' },
                                            id: { type: 'string', minLength: 1 },
                                            type: { const: 'divider' },
                                            values: { type: 'object' },
                                        },
                                    },
                                ],
                            },
                        },
                        { type: 'string' },
                        { type: 'null' },
                    ],
                },
                cta: {
                    oneOf: [
                        {
                            type: 'object',
                            required: ['kind', 'url'],
                            properties: {
                                kind: { const: 'url' },
                                url: { type: 'string', format: 'uri' },
                                label: { type: 'string', minLength: 1 },
                            },
                        },
                        { type: 'null' },
                    ],
                },
                blocks: {
                    type: 'array',
                    items: {
                        oneOf: [
                            {
                                type: 'object',
                                required: ['id', 'type', 'title', 'subtitle'],
                                properties: {
                                    id: { type: 'string', minLength: 1 },
                                    type: { const: 'hero' },
                                    title: { type: 'string', minLength: 1 },
                                    subtitle: { type: 'string', minLength: 1 },
                                },
                            },
                            {
                                type: 'object',
                                required: ['id', 'type'],
                                properties: {
                                    id: { type: 'string', minLength: 1 },
                                    type: { const: 'spacer' },
                                },
                            },
                        ],
                    },
                },
            },
        };

        const resolver = createBlueprintAjvResolver(unionFields, unionSchema);
        const result = await resolver(
            {
                data: {
                    body: [
                        {
                            kind: 'set',
                            id: 'set_1',
                            type: 'callout',
                            values: { heading: '', copy: '' },
                        },
                    ],
                    cta: { kind: 'url', url: 'not-a-valid-uri', label: '' },
                    blocks: [{ id: 'blk_1', type: 'hero' }],
                },
            },
            undefined,
            { fields: {}, shouldUseNativeValidation: false },
        );

        const flat = flattenFormErrors(result.errors);
        const paths = flat.map((e) => e.path);
        const messages = flat.map((e) => e.message);

        // Must surface nested Aesop set errors (not "Body must be a valid string.")
        expect(paths).toContain('data.body.0.values.heading');
        expect(paths).toContain('data.body.0.values.copy');
        expect(messages.some((m) => m.includes('valid string'))).toBe(false);

        // Must surface nested Link object errors (not "CTA Link must be a valid null.")
        expect(paths).toContain('data.cta.url');
        expect(messages.some((m) => m.includes('valid null'))).toBe(false);

        // Must surface matching Replicator hero block errors (not spacer discriminator error)
        expect(paths).toContain('data.blocks.0.title');
        expect(paths).toContain('data.blocks.0.subtitle');

        // Absent conditional required field whose handle collides with Object.prototype must fail
        const protoFields: ResolvedFieldDef[] = [
            {
                handle: 'trigger',
                display: 'Trigger',
                type: 'text',
                required: false,
            },
            {
                handle: 'toString',
                display: 'Proto Key',
                type: 'text',
                required: true,
                show_when: { equals: { field: 'trigger', value: 'yes' } },
            },
        ];
        const protoResolver = createBlueprintAjvResolver(protoFields, {
            type: 'object',
            properties: { trigger: { type: 'string' }, toString: { type: 'string' } },
        });
        const protoRes = await protoResolver(
            { data: { trigger: 'yes' } },
            undefined,
            { fields: {}, shouldUseNativeValidation: false },
        );
        expect(flattenFormErrors(protoRes.errors).map((e) => e.path)).toContain('data.toString');
    });

    it('compiles cleanly via getStokeAjv under strict CSP meta nonce without triggering eval', async () => {
        const meta = document.createElement('meta');
        meta.setAttribute('name', 'csp-nonce');
        meta.setAttribute('content', 'testNonce123456');
        document.head.appendChild(meta);

        const compileSpy = vi.spyOn(getStokeAjv(), 'compile');
        try {
            const resolver = createBlueprintAjvResolver(fields, jsonSchema, {
                validateSlug: true,
            });
            expect(compileSpy).toHaveBeenCalledTimes(1);

            const invalid = await resolver(
                {
                    slug: 'valid-slug',
                    data: {
                        title: '',
                        tone: 'warning',
                        warning_heading: '',
                        contact_email: 'not-an-email',
                    },
                },
                undefined,
                { fields: {}, shouldUseNativeValidation: false },
            );
            const paths = flattenFormErrors(invalid.errors).map((e) => e.path);
            expect(paths).toContain('data.title');
            expect(paths).toContain('data.warning_heading');
            expect(paths).toContain('data.contact_email');
        } finally {
            compileSpy.mockRestore();
            meta.remove();
        }
    });
});
