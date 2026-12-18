/**
 * Client-side mirror of Rust `crates/stoke-core/src/schema/condition.rs::ConditionExpr::evaluate_in`
 * and `field_value.rs` (`is_truthy`, `matches_json_value`) per `R4.1 §3.5`.
 *
 * Behavioral invariants:
 * 1. All 7 externally tagged snake_case variants: `equals`, `not_equals`, `truthy`, `in`, `all`, `any`, `not`.
 * 2. Two-scope resolution: `"root.<path>"` resolves against `ctx.root`; all other paths resolve against `ctx.local`.
 * 3. Strict non-coercive truthiness: `"0"` and `"false"` are `true`; `null`, `undefined`, `false`, `0`, `-0`, `NaN`,
 *    `""`, `[]`, and `{}` are `false`.
 * 4. Strict equality: zero cross-type coercion (`"42" !== 42`, `"true" !== true`, `true !== 1`); deep structural
 *    equality for arrays/objects; RFC 3339 UTC timestamp normalization when comparing ISO timestamps.
 */

import type { ConditionContext, ConditionExpr } from '@/types/blueprint';

const RFC3339_TIMESTAMP_RE =
    /^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$/i;

function isPlainObject(value: unknown): value is Record<string, unknown> {
    if (typeof value !== 'object' || value === null || Array.isArray(value)) {
        return false;
    }
    if (value instanceof Date) {
        return false;
    }
    const proto = Object.getPrototypeOf(value);
    return proto === Object.prototype || proto === null;
}

function parseRfc3339UtcMs(raw: string): number | null {
    if (!RFC3339_TIMESTAMP_RE.test(raw)) {
        return null;
    }
    const ms = Date.parse(raw);
    return Number.isFinite(ms) ? ms : null;
}

/**
 * Strict non-coercive truthiness matching Rust `FieldValue::is_truthy`.
 *
 * - `false` iff: `null`, `undefined`, `false`, `0`, `-0`, `NaN`, `""`, `[]`, `{}`.
 * - Non-empty strings including `"0"` and `"false"` are strictly `true`.
 */
export function isTruthy(value: unknown): boolean {
    if (value === null || value === undefined) {
        return false;
    }
    if (typeof value === 'boolean') {
        return value;
    }
    if (typeof value === 'number') {
        return value !== 0 && !Number.isNaN(value);
    }
    if (typeof value === 'string') {
        return value.length > 0;
    }
    if (Array.isArray(value)) {
        return value.length > 0;
    }
    if (value instanceof Date) {
        return !Number.isNaN(value.getTime());
    }
    if (isPlainObject(value)) {
        return Object.keys(value).length > 0;
    }
    return true;
}

/**
 * Strict typed equality matching Rust `FieldValue::matches_json_value`.
 *
 * Missing/`undefined` values normalize to `null` (matching `resolve_path(...).unwrap_or(&FieldValue::Null)`).
 */
export function matchesValue(actual: unknown, expected: unknown): boolean {
    const a = actual === undefined ? null : actual;
    const b = expected === undefined ? null : expected;

    if (a === null || b === null) {
        return a === null && b === null;
    }

    if (typeof a === 'boolean' || typeof b === 'boolean') {
        return typeof a === 'boolean' && typeof b === 'boolean' && a === b;
    }

    if (typeof a === 'number' || typeof b === 'number') {
        return (
            typeof a === 'number' &&
            typeof b === 'number' &&
            Number.isFinite(a) &&
            Number.isFinite(b) &&
            a === b
        );
    }

    if (a instanceof Date && typeof b === 'string') {
        const bMs = parseRfc3339UtcMs(b);
        return bMs !== null && a.getTime() === bMs;
    }

    if (typeof a === 'string' && typeof b === 'string') {
        if (a === b) {
            return true;
        }
        const aMs = parseRfc3339UtcMs(a);
        const bMs = parseRfc3339UtcMs(b);
        if (aMs !== null && bMs !== null) {
            return aMs === bMs;
        }
        return false;
    }

    if (Array.isArray(a) && Array.isArray(b)) {
        if (a.length !== b.length) {
            return false;
        }
        for (let i = 0; i < a.length; i += 1) {
            if (!matchesValue(a[i], b[i])) {
                return false;
            }
        }
        return true;
    }

    if (isPlainObject(a) && isPlainObject(b)) {
        const keysA = Object.keys(a);
        const keysB = Object.keys(b);
        if (keysA.length !== keysB.length) {
            return false;
        }
        for (const key of keysA) {
            if (!Object.prototype.hasOwnProperty.call(b, key)) {
                return false;
            }
            if (!matchesValue(a[key], b[key])) {
                return false;
            }
        }
        return true;
    }

    return false;
}

function lookupDotPath(source: Record<string, unknown>, path: string): unknown {
    if (!path) {
        return undefined;
    }
    const segments = path.split('.');
    let cursor: unknown = source;
    for (const seg of segments) {
        if (!seg || !isPlainObject(cursor)) {
            return undefined;
        }
        if (!Object.prototype.hasOwnProperty.call(cursor, seg)) {
            return undefined;
        }
        cursor = cursor[seg];
    }
    return cursor;
}

/**
 * Resolves a dot-separated field path inside a two-scope `ConditionContext`.
 * Paths starting with `"root."` read from `ctx.root`; all other paths read from `ctx.local`.
 */
export function resolveConditionPath(ctx: ConditionContext, path: string): unknown {
    if (!path) {
        return undefined;
    }
    if (path.startsWith('root.')) {
        return lookupDotPath(ctx.root, path.slice('root.'.length));
    }
    return lookupDotPath(ctx.local, path);
}

/**
 * Evaluates a `ConditionExpr` inside a two-scope `ConditionContext` (`root` vs `local`).
 */
export function evaluateCondition(expr: ConditionExpr, ctx: ConditionContext): boolean {
    if ('equals' in expr) {
        const resolved = resolveConditionPath(ctx, expr.equals.field);
        return matchesValue(resolved, expr.equals.value);
    }
    if ('not_equals' in expr) {
        const resolved = resolveConditionPath(ctx, expr.not_equals.field);
        return !matchesValue(resolved, expr.not_equals.value);
    }
    if ('truthy' in expr) {
        const resolved = resolveConditionPath(ctx, expr.truthy.field);
        return resolved !== undefined && isTruthy(resolved);
    }
    if ('in' in expr) {
        const { field, values } = expr.in;
        if (!Array.isArray(values) || values.length === 0) {
            return false;
        }
        const resolved = resolveConditionPath(ctx, field);
        if (Array.isArray(resolved)) {
            return resolved.some((item) => values.some((candidate) => matchesValue(item, candidate)));
        }
        return values.some((candidate) => matchesValue(resolved, candidate));
    }
    if ('all' in expr) {
        return expr.all.conditions.every((child) => evaluateCondition(child, ctx));
    }
    if ('any' in expr) {
        return expr.any.conditions.some((child) => evaluateCondition(child, ctx));
    }
    if ('not' in expr) {
        return !evaluateCondition(expr.not, ctx);
    }
    return true;
}

export interface ConditionalVisibilityField {
    show_when?: ConditionExpr | null;
    hide_when?: ConditionExpr | null;
    showWhen?: ConditionExpr | null;
    hideWhen?: ConditionExpr | null;
}

/**
 * Evaluates field visibility (`show_when` && `!hide_when`) matching Rust `FieldDefinition::is_visible_in`.
 */
export function isFieldVisible(field: ConditionalVisibilityField, ctx: ConditionContext): boolean {
    const showWhen = field.show_when ?? field.showWhen ?? null;
    const hideWhen = field.hide_when ?? field.hideWhen ?? null;
    if (showWhen && !evaluateCondition(showWhen, ctx)) {
        return false;
    }
    if (hideWhen && evaluateCondition(hideWhen, ctx)) {
        return false;
    }
    return true;
}
