/**
 * Dynamic Blueprint Draft 2020-12 JSON Schema resolver for `react-hook-form` (`R4.1 §3.2–3.4`).
 *
 * Uses Stoke's pure-JS, zero-`eval` Draft 2020-12 validator directly so client-side Blueprint
 * validation works identically under strict nonce-based CSP (`script-src 'self' 'nonce-...'`
 * without `'unsafe-eval'`) with zero AJV runtime bundle overhead. Server-side `stoke-core`
 * validation remains authoritative.
 */

import type { FieldErrors, FieldValues, Resolver, UseFormSetError } from 'react-hook-form';
import { isFieldVisible } from '@/lib/conditions';
import type { ResolvedFieldDef } from '@/types/blueprint';

export interface SchemaErrorObject {
    keyword: string;
    instancePath: string;
    schemaPath: string;
    params: Record<string, unknown>;
    message?: string;
}

export type ErrorObject = SchemaErrorObject;

export interface StokeSchemaCompiler {
    compile: (jsonSchema: Record<string, unknown>) => CompiledSchemaValidator;
}

export const STOKE_ANNOTATION_KEYWORDS = [
    'x-stoke-unique',
    'x-stoke-allowed-mimes',
    'x-stoke-conditional-required',
    'x-stoke-show-when',
    'x-stoke-hide-when',
] as const;

const SLUG_REGEX = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;

let cachedCompiler: StokeSchemaCompiler | null = null;

/**
 * Returns the singleton zero-`eval` Draft 2020-12 schema compiler configured for Stoke
 * Blueprint schemas (nullable union types, `x-stoke-*` annotations, strict CSP compliance).
 */
export function getStokeAjv(): StokeSchemaCompiler {
    if (cachedCompiler) {
        return cachedCompiler;
    }
    cachedCompiler = {
        compile(jsonSchema: Record<string, unknown>): CompiledSchemaValidator {
            return createCspSafeValidator(jsonSchema);
        },
    };
    return cachedCompiler;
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

const FORBIDDEN_PROTO_KEYS = new Set(['__proto__', 'constructor', 'prototype']);

function hasOwn(obj: object, key: string): boolean {
    return Object.prototype.hasOwnProperty.call(obj, key);
}

function setNestedRhfError(target: Record<string, unknown>, dotPath: string, message: string): void {
    const parts = dotPath.split('.').filter(Boolean);
    if (parts.length === 0) return;
    if (parts.some((part) => FORBIDDEN_PROTO_KEYS.has(part))) return;

    let cursor = target;
    for (let i = 0; i < parts.length - 1; i += 1) {
        const key = parts[i];
        const nextIsIndex = /^\d+$/.test(parts[i + 1]);
        const existing = hasOwn(cursor, key) ? cursor[key] : undefined;
        if (!existing || typeof existing !== 'object') {
            cursor[key] = nextIsIndex ? [] : {};
        }
        cursor = cursor[key] as Record<string, unknown>;
    }

    const leaf = parts[parts.length - 1];
    if (!hasOwn(cursor, leaf) || !cursor[leaf]) {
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

        const rawVal = hasOwn(localData, field.handle) ? localData[field.handle] : undefined;
        const required = isFieldRequired(field);
        const conditional = isConditionalField(field);

        // Enforce `x-stoke-conditional-required` on currently visible conditional fields.
        if (required && conditional && isEmptyFieldValue(rawVal)) {
            setNestedRhfError(errors, fieldPath, `${field.display} is required.`);
        }

        if (!hasOwn(localData, field.handle)) {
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
 * Pure-JS Draft 2020-12 JSON Schema evaluator used automatically when strict nonce-based CSP
 * (`script-src 'self' 'nonce-...'` without `'unsafe-eval'`) blocks `Ajv.compile()`'s `new Function()`.
 *
 * Keeps client-side Blueprint validation working identically under strict CSP without weakening
 * the Control Panel's `script-src` policy. Server-side `stoke-core` validation remains authoritative.
 */
interface CompiledSchemaValidator {
    (data: unknown): boolean;
    errors?: ErrorObject[] | null;
}

const SIMPLE_EMAIL_RE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
const ISO_DATE_RE = /^\d{4}-\d{2}-\d{2}$/;
const ISO_DATETIME_RE = /^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$/i;
const MAX_FALLBACK_SCHEMA_DEPTH = 32;

function escapeJsonPointerSegment(seg: string): string {
    return seg.replace(/~/g, '~0').replace(/\//g, '~1');
}

function matchesJsonType(value: unknown, expected: string): boolean {
    switch (expected) {
        case 'null':
            return value === null;
        case 'boolean':
            return typeof value === 'boolean';
        case 'string':
            return typeof value === 'string';
        case 'number':
            return typeof value === 'number' && Number.isFinite(value);
        case 'integer':
            return typeof value === 'number' && Number.isInteger(value);
        case 'array':
            return Array.isArray(value);
        case 'object':
            return value !== null && typeof value === 'object' && !Array.isArray(value);
        default:
            return true;
    }
}

function resolveLocalRef(
    rootSchema: Record<string, unknown>,
    ref: string,
): Record<string, unknown> | null {
    if (!ref.startsWith('#/')) {
        return null;
    }
    const parts = ref
        .slice(2)
        .split('/')
        .map((seg) => seg.replace(/~1/g, '/').replace(/~0/g, '~'));
    let cursor: unknown = rootSchema;
    for (const part of parts) {
        if (!cursor || typeof cursor !== 'object' || !hasOwn(cursor, part)) {
            return null;
        }
        cursor = (cursor as Record<string, unknown>)[part];
    }
    return cursor && typeof cursor === 'object' && !Array.isArray(cursor)
        ? (cursor as Record<string, unknown>)
        : null;
}

function isValidCalendarDate(value: string): boolean {
    if (!ISO_DATE_RE.test(value)) {
        return false;
    }
    const [yStr, mStr, dStr] = value.split('-');
    const year = Number(yStr);
    const month = Number(mStr);
    const day = Number(dStr);
    if (month < 1 || month > 12 || day < 1 || day > 31) {
        return false;
    }
    const dt = new Date(Date.UTC(year, month - 1, day));
    return (
        dt.getUTCFullYear() === year &&
        dt.getUTCMonth() === month - 1 &&
        dt.getUTCDate() === day
    );
}

function checkFormatValue(format: string, value: string): boolean {
    switch (format) {
        case 'email':
            return SIMPLE_EMAIL_RE.test(value);
        case 'date':
            return isValidCalendarDate(value);
        case 'date-time': {
            if (!ISO_DATETIME_RE.test(value)) {
                return false;
            }
            const datePart = value.slice(0, 10);
            return isValidCalendarDate(datePart) && !Number.isNaN(Date.parse(value));
        }
        case 'uri':
        case 'url':
            try {
                const parsed = new URL(value);
                return parsed.protocol === 'http:' || parsed.protocol === 'https:';
            } catch {
                return false;
            }
        default:
            return true;
    }
}

function makeError(
    instancePath: string,
    keyword: string,
    params: Record<string, unknown>,
    message: string,
): ErrorObject {
    return {
        keyword,
        instancePath,
        schemaPath: `#/${keyword}`,
        params,
        message,
    };
}

function validateFallbackNode(
    rootSchema: Record<string, unknown>,
    schema: Record<string, unknown>,
    value: unknown,
    instancePath: string,
    errors: ErrorObject[],
    depth: number,
): void {
    if (depth > MAX_FALLBACK_SCHEMA_DEPTH) {
        return;
    }

    if (typeof schema.$ref === 'string') {
        const target = resolveLocalRef(rootSchema, schema.$ref);
        if (target) {
            validateFallbackNode(rootSchema, target, value, instancePath, errors, depth + 1);
            return;
        }
    }

    if (schema.type !== undefined) {
        const types = Array.isArray(schema.type) ? schema.type : [schema.type];
        const ok = types.some((t) => typeof t === 'string' && matchesJsonType(value, t));
        if (!ok) {
            errors.push(
                makeError(
                    instancePath,
                    'type',
                    { type: types.join(' or ') },
                    `must be ${types.join(' or ')}`,
                ),
            );
            return;
        }
    }

    if ('const' in schema && value !== schema.const) {
        errors.push(
            makeError(instancePath, 'const', { allowedValue: schema.const }, 'must match expected value'),
        );
    }

    if (Array.isArray(schema.enum)) {
        const matched = schema.enum.some((entry) => Object.is(entry, value));
        if (!matched) {
            errors.push(
                makeError(instancePath, 'enum', { allowedValues: schema.enum }, 'must be one of the allowed values'),
            );
        }
    }

    if (typeof value === 'string') {
        const charLen = Array.from(value).length;
        if (typeof schema.minLength === 'number' && charLen < schema.minLength) {
            errors.push(
                makeError(
                    instancePath,
                    'minLength',
                    { limit: schema.minLength },
                    `must NOT have fewer than ${schema.minLength} characters`,
                ),
            );
        }
        if (typeof schema.maxLength === 'number' && charLen > schema.maxLength) {
            errors.push(
                makeError(
                    instancePath,
                    'maxLength',
                    { limit: schema.maxLength },
                    `must NOT have more than ${schema.maxLength} characters`,
                ),
            );
        }
        if (typeof schema.pattern === 'string') {
            let re: RegExp | null = null;
            try {
                re = new RegExp(schema.pattern, 'u');
            } catch {
                try {
                    re = new RegExp(schema.pattern);
                } catch {
                    re = null;
                }
            }
            if (re && !re.test(value)) {
                errors.push(
                    makeError(
                        instancePath,
                        'pattern',
                        { pattern: schema.pattern },
                        `must match pattern "${schema.pattern}"`,
                    ),
                );
            }
        }
        if (typeof schema.format === 'string' && !checkFormatValue(schema.format, value)) {
            errors.push(
                makeError(
                    instancePath,
                    'format',
                    { format: schema.format },
                    `must match format "${schema.format}"`,
                ),
            );
        }
    }

    if (typeof value === 'number' && Number.isFinite(value)) {
        if (typeof schema.minimum === 'number' && value < schema.minimum) {
            errors.push(
                makeError(
                    instancePath,
                    'minimum',
                    { limit: schema.minimum },
                    `must be >= ${schema.minimum}`,
                ),
            );
        }
        if (typeof schema.maximum === 'number' && value > schema.maximum) {
            errors.push(
                makeError(
                    instancePath,
                    'maximum',
                    { limit: schema.maximum },
                    `must be <= ${schema.maximum}`,
                ),
            );
        }
        if (typeof schema.multipleOf === 'number' && Number.isFinite(schema.multipleOf) && schema.multipleOf > 0) {
            const quotient = value / schema.multipleOf;
            const nearest = Math.round(quotient);
            if (!Number.isFinite(quotient) || Math.abs(quotient - nearest) > 1e-9 * Math.max(1, Math.abs(quotient))) {
                errors.push(
                    makeError(
                        instancePath,
                        'multipleOf',
                        { multipleOf: schema.multipleOf },
                        `must be a multiple of ${schema.multipleOf}`,
                    ),
                );
            }
        }
    }

    if (Array.isArray(value)) {
        if (typeof schema.minItems === 'number' && value.length < schema.minItems) {
            errors.push(
                makeError(
                    instancePath,
                    'minItems',
                    { limit: schema.minItems },
                    `must NOT have fewer than ${schema.minItems} items`,
                ),
            );
        }
        if (typeof schema.maxItems === 'number' && value.length > schema.maxItems) {
            errors.push(
                makeError(
                    instancePath,
                    'maxItems',
                    { limit: schema.maxItems },
                    `must NOT have more than ${schema.maxItems} items`,
                ),
            );
        }
        if (schema.uniqueItems === true && value.length > 1) {
            const seen = new Set<string>();
            let hasDuplicate = false;
            for (const item of value) {
                const key = typeof item === 'object' && item !== null ? JSON.stringify(item) : `${typeof item}:${String(item)}`;
                if (seen.has(key)) {
                    hasDuplicate = true;
                    break;
                }
                seen.add(key);
            }
            if (hasDuplicate) {
                errors.push(
                    makeError(
                        instancePath,
                        'uniqueItems',
                        {},
                        'must NOT have duplicate items',
                    ),
                );
            }
        }
        if (schema.items === false && value.length > 0) {
            errors.push(
                makeError(
                    instancePath,
                    'items',
                    {},
                    'must NOT have any items',
                ),
            );
        } else if (schema.items && typeof schema.items === 'object' && !Array.isArray(schema.items)) {
            const itemSchema = schema.items as Record<string, unknown>;
            value.forEach((item, idx) => {
                validateFallbackNode(
                    rootSchema,
                    itemSchema,
                    item,
                    `${instancePath}/${idx}`,
                    errors,
                    depth + 1,
                );
            });
        }
    }

    if (value !== null && typeof value === 'object' && !Array.isArray(value)) {
        const obj = value as Record<string, unknown>;
        if (Array.isArray(schema.required)) {
            for (const req of schema.required) {
                if (typeof req === 'string' && (!hasOwn(obj, req) || obj[req] === undefined)) {
                    errors.push(
                        makeError(
                            instancePath,
                            'required',
                            { missingProperty: req },
                            `must have required property '${req}'`,
                        ),
                    );
                }
            }
        }
        const props =
            schema.properties &&
            typeof schema.properties === 'object' &&
            !Array.isArray(schema.properties)
                ? (schema.properties as Record<string, unknown>)
                : null;
        if (props) {
            for (const [key, propSchema] of Object.entries(props)) {
                if (
                    hasOwn(obj, key) &&
                    obj[key] !== undefined &&
                    propSchema &&
                    typeof propSchema === 'object' &&
                    !Array.isArray(propSchema)
                ) {
                    validateFallbackNode(
                        rootSchema,
                        propSchema as Record<string, unknown>,
                        obj[key],
                        `${instancePath}/${escapeJsonPointerSegment(key)}`,
                        errors,
                        depth + 1,
                    );
                }
            }
        }
        if (schema.additionalProperties === false) {
            for (const key of Object.keys(obj)) {
                if (obj[key] === undefined) continue;
                if (!props || !hasOwn(props, key)) {
                    errors.push(
                        makeError(
                            instancePath,
                            'additionalProperties',
                            { additionalProperty: key },
                            `must NOT have additional property '${key}'`,
                        ),
                    );
                }
            }
        }
    }

    if (Array.isArray(schema.allOf)) {
        for (const sub of schema.allOf) {
            if (sub && typeof sub === 'object' && !Array.isArray(sub)) {
                validateFallbackNode(
                    rootSchema,
                    sub as Record<string, unknown>,
                    value,
                    instancePath,
                    errors,
                    depth + 1,
                );
            }
        }
    }

    const unionKey = Array.isArray(schema.oneOf)
        ? 'oneOf'
        : Array.isArray(schema.anyOf)
          ? 'anyOf'
          : null;
    if (unionKey) {
        const branches = schema[unionKey] as unknown[];
        const branchErrors: ErrorObject[][] = [];
        let matchedCount = 0;
        for (const sub of branches) {
            if (!sub || typeof sub !== 'object' || Array.isArray(sub)) continue;
            const localErrors: ErrorObject[] = [];
            validateFallbackNode(
                rootSchema,
                sub as Record<string, unknown>,
                value,
                instancePath,
                localErrors,
                depth + 1,
            );
            if (localErrors.length === 0) {
                matchedCount += 1;
            } else {
                branchErrors.push(localErrors);
            }
        }
        const ok = unionKey === 'oneOf' ? matchedCount === 1 : matchedCount >= 1;
        if (!ok) {
            // Rank failing union branches by structural match before error count so an array/object
            // branch with nested field errors is never beaten by a 1-error `{ type: "string" }` or
            // `{ type: "null" }` branch (e.g. Aesop with `allow_markdown_input: true`, optional
            // `link`, or Replicator/Aesop blocks with `const` `kind`/`type` discriminators).
            const kindPath = `${instancePath}/kind`;
            const typePath = `${instancePath}/type`;
            const scoreBranch = (errs: ErrorObject[]): [number, number, number] => {
                let rootTypeMismatch = 0;
                let discriminatorMismatches = 0;
                for (const err of errs) {
                    if (err.instancePath === instancePath && err.keyword === 'type') {
                        rootTypeMismatch = 1;
                    } else if (
                        (err.keyword === 'const' || err.keyword === 'enum') &&
                        (err.instancePath === kindPath || err.instancePath === typePath)
                    ) {
                        discriminatorMismatches += 1;
                    }
                }
                return [rootTypeMismatch, discriminatorMismatches, errs.length];
            };
            branchErrors.sort((a, b) => {
                const [aType, aDisc, aLen] = scoreBranch(a);
                const [bType, bDisc, bLen] = scoreBranch(b);
                if (aType !== bType) return aType - bType;
                if (aDisc !== bDisc) return aDisc - bDisc;
                return aLen - bLen;
            });
            if (branchErrors[0]) {
                errors.push(...branchErrors[0]);
            }
            errors.push(
                makeError(
                    instancePath,
                    unionKey,
                    { passingSchemas: null },
                    `must match ${unionKey} schema`,
                ),
            );
        }
    }
}

/**
 * Creates a pure-JS, zero-`eval` Draft 2020-12 validator compatible with strict nonce-based CSP.
 */
export function createCspSafeValidator(
    jsonSchema: Record<string, unknown>,
): CompiledSchemaValidator {
    const fn: CompiledSchemaValidator = (data: unknown) => {
        const collected: ErrorObject[] = [];
        validateFallbackNode(jsonSchema, jsonSchema, data, '', collected, 0);
        fn.errors = collected.length > 0 ? collected : null;
        return collected.length === 0;
    };
    fn.errors = null;
    return fn;
}

function compileSchemaWithCspFallback(
    jsonSchema: Record<string, unknown>,
): CompiledSchemaValidator {
    return getStokeAjv().compile(jsonSchema);
}

/**
 * Compiles a Blueprint's Draft 2020-12 JSON Schema once (memoize by `blueprint.key` + `etag`
 * inside `useMemo`) into a `react-hook-form` Resolver mirroring `stoke-core`:
 * 1. Recursively prunes hidden fields (`show_when`/`hide_when`) using two-scope `{ root, local }`.
 * 2. Normalizes cleared optional formatted scalars (`""` -> `null`) for nullable union schemas.
 * 3. Runs compiled `Ajv2020` validation (or automatic CSP-safe pure-JS fallback when strict CSP
 *    blocks `new Function`) against `visibleData`.
 * 4. Enforces `x-stoke-conditional-required` on currently visible conditional fields.
 */
export function createBlueprintAjvResolver<T extends FieldValues>(
    fields: readonly ResolvedFieldDef[],
    jsonSchema: Record<string, unknown>,
    options: BlueprintResolverOptions = {},
): Resolver<T> {
    const validate = compileSchemaWithCspFallback(jsonSchema);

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
                // Skip noisy union-branch wrapper errors when specific leaf errors exist underneath
                // (including `required` property errors attached to the same object `instancePath`).
                if (
                    (err.keyword === 'oneOf' || err.keyword === 'anyOf') &&
                    validate.errors.some(
                        (other) =>
                            other !== err &&
                            other.keyword !== 'oneOf' &&
                            other.keyword !== 'anyOf' &&
                            ((other.instancePath.startsWith(`${err.instancePath}/`) &&
                                other.instancePath.length > err.instancePath.length) ||
                                (other.instancePath === err.instancePath &&
                                    other.keyword === 'required')),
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
