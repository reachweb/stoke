/**
 * Dynamic Blueprint Draft 2020-12 JSON Schema resolver for `react-hook-form` (`R4.1 §3.2–3.4`).
 *
 * Built directly on `ajv/dist/2020` + `ajv-formats` (intentionally avoiding `@hookform/resolvers`,
 * which hardcodes Draft-07 `new Ajv()` and fails on Stoke's Draft 2020-12 `$schema`, nullable union
 * types, and 5 `x-stoke-*` keywords).
 */

import Ajv2020, { type ErrorObject } from 'ajv/dist/2020';
import addFormats from 'ajv-formats';
import type { FieldErrors, FieldValues, Resolver, UseFormSetError } from 'react-hook-form';
import { isFieldVisible } from '@/lib/conditions';
import type { ResolvedFieldDef } from '@/types/blueprint';

export const STOKE_ANNOTATION_KEYWORDS = [
    'x-stoke-unique',
    'x-stoke-allowed-mimes',
    'x-stoke-conditional-required',
    'x-stoke-show-when',
    'x-stoke-hide-when',
] as const;

const SLUG_REGEX = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;

let cachedAjv: Ajv2020 | null = null;

/**
 * Returns the singleton Draft 2020-12 AJV instance configured for Stoke Blueprint schemas:
 * `allowUnionTypes: true`, `strictTypes: false`, `strictSchema: true`, `ajv-formats`,
 * and all 5 `x-stoke-*` annotation keywords explicitly registered.
 */
export function getStokeAjv(): Ajv2020 {
    if (cachedAjv) {
        return cachedAjv;
    }
    const ajv = new Ajv2020({
        allErrors: true,
        allowUnionTypes: true,
        strictTypes: false,
        strictSchema: true,
        $data: false,
    });
    addFormats(ajv);
    for (const keyword of STOKE_ANNOTATION_KEYWORDS) {
        ajv.addKeyword(keyword);
    }
    cachedAjv = ajv;
    return ajv;
}

/**
 * Converts an AJV JSON Pointer (`"/blocks/1/cta_url"`) + `missingProperty` into a
 * `react-hook-form` dot-path matching `src/compat/inertia.rs::normalize_field_path`
 * (`"data.blocks.1.cta_url"`).
 */
export function ajvErrorToFieldPath(err: ErrorObject, rootPrefix = 'data'): string {
    const segments = err.instancePath
        .split('/')
        .filter(Boolean)
        .map((seg) => seg.replace(/~1/g, '/').replace(/~0/g, '~'));

    if (err.keyword === 'required' && typeof err.params?.missingProperty === 'string') {
        segments.push(err.params.missingProperty);
    }

    return segments.length > 0 ? `${rootPrefix}.${segments.join('.')}` : rootPrefix;
}

function setNestedRhfError(target: Record<string, unknown>, dotPath: string, message: string): void {
    const parts = dotPath.split('.').filter(Boolean);
    if (parts.length === 0) return;

    let cursor = target;
    for (let i = 0; i < parts.length - 1; i += 1) {
        const key = parts[i];
        const nextIsIndex = /^\d+$/.test(parts[i + 1]);
        const existing = cursor[key];
        if (!existing || typeof existing !== 'object') {
            cursor[key] = nextIsIndex ? [] : {};
        }
        cursor = cursor[key] as Record<string, unknown>;
    }

    const leaf = parts[parts.length - 1];
    if (!cursor[leaf]) {
        cursor[leaf] = { type: 'ajv', message };
    }
}

function isEmptyFieldValue(val: unknown): boolean {
    if (val === null || val === undefined) return true;
    if (typeof val === 'string') return val.trim().length === 0;
    if (typeof val === 'number') return Number.isNaN(val);
    if (Array.isArray(val)) return val.length === 0;
    return false;
}

function isFieldRequired(field: ResolvedFieldDef): boolean {
    if (field.required) return true;
    return Boolean(field.validate?.some((rule) => rule.rule === 'required'));
}

function isConditionalField(field: ResolvedFieldDef): boolean {
    return Boolean(field.show_when ?? field.showWhen ?? field.hide_when ?? field.hideWhen);
}

function isClearedLinkValue(val: unknown): boolean {
    if (!val || typeof val !== 'object' || Array.isArray(val)) {
        return false;
    }
    const obj = val as Record<string, unknown>;
    const kind = obj.kind;
    if (kind === 'url') {
        return typeof obj.url !== 'string' || obj.url.trim().length === 0;
    }
    if (kind === 'entry') {
        return typeof obj.entry_id !== 'string' || obj.entry_id.trim().length === 0;
    }
    if (kind === 'email') {
        return typeof obj.email !== 'string' || obj.email.trim().length === 0;
    }
    return true;
}

const RAW_TEXT_FIELD_TYPES = new Set(['text', 'textarea', 'markdown', 'code']);

function pruneAndNormalizeVisibleData(
    fields: readonly ResolvedFieldDef[],
    localData: Record<string, unknown>,
    rootData: Record<string, unknown>,
    pathPrefix: string,
    errors: Record<string, unknown>,
    fieldDisplayByPath: Map<string, string>,
): Record<string, unknown> {
    const pruned: Record<string, unknown> = {};

    for (const field of fields) {
        const fieldPath = `${pathPrefix}.${field.handle}`;
        fieldDisplayByPath.set(fieldPath, field.display);

        const visible = isFieldVisible(field, { root: rootData, local: localData });
        if (!visible) {
            continue;
        }

        const rawVal = localData[field.handle];
        const required = isFieldRequired(field);
        const conditional = isConditionalField(field);

        // Enforce `x-stoke-conditional-required` on currently visible conditional fields.
        if (required && conditional && isEmptyFieldValue(rawVal)) {
            setNestedRhfError(errors, fieldPath, `${field.display} is required.`);
        }

        if (!(field.handle in localData)) {
            continue;
        }

        // Normalize cleared optional non-text inputs (`""` / `NaN` / empty link -> `null`)
        // so optional `date`/`color`/`slug`/`number`/`select`/`link` fields match Stoke's
        // nullable Draft 2020-12 union schemas (`["string", "null"]`, etc.).
        if (!required) {
            if (rawVal === '' && !RAW_TEXT_FIELD_TYPES.has(field.type)) {
                pruned[field.handle] = null;
                continue;
            }
            if (field.type === 'number' && (rawVal === '' || (typeof rawVal === 'number' && Number.isNaN(rawVal)))) {
                pruned[field.handle] = null;
                continue;
            }
            if (field.type === 'link' && isClearedLinkValue(rawVal)) {
                pruned[field.handle] = null;
                continue;
            }
            if (
                (field.type === 'text' || field.type === 'textarea') &&
                rawVal === '' &&
                field.validate?.some((r) =>
                    r.rule === 'email' ||
                    r.rule === 'url' ||
                    r.rule === 'regex' ||
                    r.rule === 'min_length',
                )
            ) {
                pruned[field.handle] = null;
                continue;
            }
        }

        if (
            field.type === 'group' &&
            field.fields &&
            rawVal &&
            typeof rawVal === 'object' &&
            !Array.isArray(rawVal)
        ) {
            pruned[field.handle] = pruneAndNormalizeVisibleData(
                field.fields,
                rawVal as Record<string, unknown>,
                rootData,
                fieldPath,
                errors,
                fieldDisplayByPath,
            );
        } else if (field.type === 'replicator' && Array.isArray(rawVal)) {
            const blocksByHandle = new Map(
                (field.blocks ?? []).map((blk) => [blk.handle, blk]),
            );
            pruned[field.handle] = rawVal.map((item, idx) => {
                if (!item || typeof item !== 'object' || Array.isArray(item)) {
                    return item;
                }
                const rec = item as Record<string, unknown>;
                const blockType = typeof rec.type === 'string' ? rec.type : '';
                const blockSchema = blocksByHandle.get(blockType);
                if (!blockSchema) {
                    return rec;
                }
                const blockValues: Record<string, unknown> = {};
                for (const [k, v] of Object.entries(rec)) {
                    if (k === 'id' || k === 'type' || k === 'enabled') continue;
                    blockValues[k] = v;
                }
                const normalizedValues = pruneAndNormalizeVisibleData(
                    blockSchema.fields,
                    blockValues,
                    rootData,
                    `${fieldPath}.${idx}`,
                    errors,
                    fieldDisplayByPath,
                );
                return {
                    id: rec.id,
                    type: rec.type,
                    enabled: typeof rec.enabled === 'boolean' ? rec.enabled : true,
                    ...normalizedValues,
                };
            });
        } else if (field.type === 'aesop' && Array.isArray(rawVal)) {
            const setsByHandle = new Map(
                (field.blocks ?? []).map((blk) => [blk.handle, blk]),
            );
            pruned[field.handle] = rawVal.map((item, idx) => {
                if (!item || typeof item !== 'object' || Array.isArray(item)) {
                    return item;
                }
                const rec = item as Record<string, unknown>;
                if (rec.kind !== 'set') {
                    return rec;
                }
                const blockType = typeof rec.type === 'string' ? rec.type : '';
                const blockSchema = setsByHandle.get(blockType);
                const rawValues =
                    rec.values && typeof rec.values === 'object' && !Array.isArray(rec.values)
                        ? (rec.values as Record<string, unknown>)
                        : {};
                if (!blockSchema) {
                    return rec;
                }
                const normalizedValues = pruneAndNormalizeVisibleData(
                    blockSchema.fields,
                    rawValues,
                    rootData,
                    `${fieldPath}.${idx}.values`,
                    errors,
                    fieldDisplayByPath,
                );
                return {
                    kind: 'set',
                    id: rec.id,
                    type: rec.type,
                    enabled: typeof rec.enabled === 'boolean' ? rec.enabled : true,
                    values: normalizedValues,
                };
            });
        } else {
            pruned[field.handle] = rawVal;
        }
    }

    return pruned;
}

/**
 * Formats an AJV error into a concise, human-friendly editorial message.
 */
export function formatAjvErrorMessage(
    err: ErrorObject,
    fieldDisplay?: string,
): string {
    const label = fieldDisplay ?? 'This field';
    switch (err.keyword) {
        case 'required':
            return `${label} is required.`;
        case 'minLength': {
            const limit = Number(err.params?.limit ?? 1);
            return limit === 1
                ? `${label} is required.`
                : `${label} must be at least ${limit} characters.`;
        }
        case 'maxLength':
            return `${label} must be at most ${err.params?.limit} characters.`;
        case 'minimum':
            return `${label} must be at least ${err.params?.limit}.`;
        case 'maximum':
            return `${label} must be at most ${err.params?.limit}.`;
        case 'minItems':
            return `Select at least ${err.params?.limit} item${err.params?.limit === 1 ? '' : 's'}.`;
        case 'maxItems':
            return `Select at most ${err.params?.limit} item${err.params?.limit === 1 ? '' : 's'}.`;
        case 'format': {
            const fmt = String(err.params?.format ?? '');
            if (fmt === 'email') return 'Enter a valid email address.';
            if (fmt === 'date') return 'Enter a valid date (YYYY-MM-DD).';
            if (fmt === 'date-time') return 'Enter a valid date and time.';
            return `${label} format is invalid.`;
        }
        case 'pattern':
            return `${label} does not match the required format.`;
        case 'enum':
            return `Choose a valid option for ${label}.`;
        case 'type':
            return `${label} must be a valid ${String(err.params?.type ?? 'value')}.`;
        default:
            return err.message ? `${label}: ${err.message}.` : `${label} is invalid.`;
    }
}

export interface BlueprintResolverOptions {
    /** When true, also validates top-level `values.slug` against Stoke's canonical slug pattern. */
    validateSlug?: boolean;
}

/**
 * Compiles a Blueprint's Draft 2020-12 JSON Schema once (memoize by `blueprint.key` + `etag`
 * inside `useMemo`) into a `react-hook-form` Resolver mirroring `stoke-core`:
 * 1. Recursively prunes hidden fields (`show_when`/`hide_when`) using two-scope `{ root, local }`.
 * 2. Normalizes cleared optional formatted scalars (`""` -> `null`) for nullable union schemas.
 * 3. Runs compiled `Ajv2020` validation against `visibleData`.
 * 4. Enforces `x-stoke-conditional-required` on currently visible conditional fields.
 */
export function createBlueprintAjvResolver<T extends FieldValues>(
    fields: readonly ResolvedFieldDef[],
    jsonSchema: Record<string, unknown>,
    options: BlueprintResolverOptions = {},
): Resolver<T> {
    const validate = getStokeAjv().compile(jsonSchema);

    return async (values) => {
        const errors: Record<string, unknown> = {};

        if (options.validateSlug) {
            const rawSlug = typeof values.slug === 'string' ? values.slug.trim() : '';
            if (!rawSlug) {
                setNestedRhfError(errors, 'slug', 'Slug is required.');
            } else if (!SLUG_REGEX.test(rawSlug)) {
                setNestedRhfError(
                    errors,
                    'slug',
                    'Slug must use lowercase letters, numbers, and single hyphens.',
                );
            }
        }

        const rawData =
            values.data && typeof values.data === 'object' && !Array.isArray(values.data)
                ? (values.data as Record<string, unknown>)
                : {};
        const displayByPath = new Map<string, string>();

        const visibleData = pruneAndNormalizeVisibleData(
            fields,
            rawData,
            rawData,
            'data',
            errors,
            displayByPath,
        );

        const valid = validate(visibleData);
        if (!valid && validate.errors) {
            for (const err of validate.errors) {
                // Skip noisy union-branch wrapper errors when specific leaf errors exist underneath.
                if (
                    err.keyword === 'oneOf' &&
                    validate.errors.some(
                        (other) =>
                            other !== err &&
                            other.instancePath.startsWith(err.instancePath) &&
                            other.instancePath.length > err.instancePath.length,
                    )
                ) {
                    continue;
                }
                const path = ajvErrorToFieldPath(err, 'data');
                const message = formatAjvErrorMessage(err, displayByPath.get(path));
                setNestedRhfError(errors, path, message);
            }
        }

        if (Object.keys(errors).length > 0) {
            return { values: {} as Record<string, never>, errors: errors as FieldErrors<T> };
        }

        return {
            values: {
                ...values,
                data: visibleData,
            } as T,
            errors: {} as Record<string, never>,
        };
    };
}

/**
 * Hydrates Inertia / `422` JSON server validation error bags (dot-notation keys from
 * `src/compat/inertia.rs::to_invalid_input`) directly into `react-hook-form` via `setError`.
 */
export function applyServerErrorsToForm<T extends FieldValues>(
    serverErrors: Record<string, string | string[]>,
    setError: UseFormSetError<T>,
): { firstErrorPath: string | null; count: number } {
    let firstErrorPath: string | null = null;
    let count = 0;

    for (const [rawPath, rawVal] of Object.entries(serverErrors)) {
        const message = Array.isArray(rawVal) ? rawVal[0] : rawVal;
        if (!message) continue;
        const normalizedPath = rawPath === 'meta.slug' ? 'slug' : rawPath;
        setError(normalizedPath as Parameters<UseFormSetError<T>>[0], {
            type: 'server',
            message,
        });
        if (!firstErrorPath) {
            firstErrorPath = normalizedPath;
        }
        count += 1;
    }

    return { firstErrorPath, count };
}

/**
 * Recursively flattens `react-hook-form` `formState.errors` into a list of `{ path, message }`
 * entries for Section Tab error count badges, summary toasts, and "Jump to first" scrolling.
 */
export function flattenFormErrors(
    errors: unknown,
    prefix = '',
    out: Array<{ path: string; message: string }> = [],
): Array<{ path: string; message: string }> {
    if (!errors || typeof errors !== 'object') {
        return out;
    }

    const record = errors as Record<string, unknown>;
    if (typeof record.message === 'string' && record.message.length > 0 && prefix) {
        out.push({ path: prefix, message: record.message });
        return out;
    }

    if (Array.isArray(errors)) {
        errors.forEach((item, idx) => {
            if (item) {
                flattenFormErrors(item, prefix ? `${prefix}.${idx}` : String(idx), out);
            }
        });
        return out;
    }

    for (const [key, value] of Object.entries(record)) {
        if (key === 'ref' || key === 'type' || key === 'types' || !value) continue;
        const nextPath = prefix ? `${prefix}.${key}` : key;
        flattenFormErrors(value, nextPath, out);
    }

    return out;
}
