import type { ConditionExpr } from '@/types/blueprint';

export type SimpleConditionOp = 'equals' | 'not_equals' | 'in' | 'truthy' | 'falsy';

export interface SimpleConditionRow {
    field: string;
    operator: SimpleConditionOp;
    value: string;
}

export interface ParsedConditionRows {
    rows: SimpleConditionRow[];
    /** True when the incoming AST uses operators (`any`, nested `not`, etc.) the simple row UI cannot edit without data loss. */
    preservedComplex: boolean;
}

function isRecord(v: unknown): v is Record<string, unknown> {
    return typeof v === 'object' && v !== null && !Array.isArray(v);
}

/** Coerces boolean string literals while preserving other strings for Rust `FieldValue::matches_json_value`. */
export function coerceConditionScalar(raw: string): unknown {
    const trimmed = raw.trim();
    if (trimmed === 'true') return true;
    if (trimmed === 'false') return false;
    return trimmed;
}

function parseSingleLeaf(cond: ConditionExpr): SimpleConditionRow | null {
    if (!isRecord(cond)) return null;

    if ('equals' in cond && isRecord(cond.equals) && typeof cond.equals.field === 'string') {
        return {
            field: cond.equals.field,
            operator: 'equals',
            value: cond.equals.value == null ? '' : String(cond.equals.value),
        };
    }

    if (
        'not_equals' in cond &&
        isRecord(cond.not_equals) &&
        typeof cond.not_equals.field === 'string'
    ) {
        return {
            field: cond.not_equals.field,
            operator: 'not_equals',
            value: cond.not_equals.value == null ? '' : String(cond.not_equals.value),
        };
    }

    if ('truthy' in cond && isRecord(cond.truthy) && typeof cond.truthy.field === 'string') {
        return {
            field: cond.truthy.field,
            operator: 'truthy',
            value: '',
        };
    }

    if (
        'not' in cond &&
        isRecord(cond.not) &&
        'truthy' in cond.not &&
        isRecord(cond.not.truthy) &&
        typeof cond.not.truthy.field === 'string'
    ) {
        return {
            field: cond.not.truthy.field,
            operator: 'falsy',
            value: '',
        };
    }

    if (
        'in' in cond &&
        isRecord(cond.in) &&
        typeof cond.in.field === 'string' &&
        Array.isArray(cond.in.values)
    ) {
        return {
            field: cond.in.field,
            operator: 'in',
            value: cond.in.values.map((v) => String(v ?? '')).join(', '),
        };
    }

    return null;
}

/**
 * Parses a Rust externally-tagged [`ConditionExpr`] into simple editable AND rows.
 * Flags `preservedComplex: true` if the expression uses `any`, nested `not`, or nested groups
 * so callers can preserve the original AST verbatim instead of silently wiping it to `null`.
 */
export function parseConditionToRows(
    cond: ConditionExpr | null | undefined,
): ParsedConditionRows {
    if (!cond || !isRecord(cond)) {
        return { rows: [], preservedComplex: false };
    }

    if ('all' in cond && isRecord(cond.all) && Array.isArray(cond.all.conditions)) {
        const rows: SimpleConditionRow[] = [];
        for (const sub of cond.all.conditions) {
            const parsed = parseSingleLeaf(sub as ConditionExpr);
            if (!parsed) {
                return { rows: [], preservedComplex: true };
            }
            rows.push(parsed);
        }
        return { rows, preservedComplex: false };
    }

    const leaf = parseSingleLeaf(cond);
    if (leaf) {
        return { rows: [leaf], preservedComplex: false };
    }

    return { rows: [], preservedComplex: true };
}

/** Serializes a single simple row into a Rust externally-tagged [`ConditionExpr`]. */
export function serializeSimpleConditionRow(row: SimpleConditionRow): ConditionExpr | null {
    const field = row.field.trim();
    if (!field) return null;

    switch (row.operator) {
        case 'equals':
            return { equals: { field, value: coerceConditionScalar(row.value) } };
        case 'not_equals':
            return { not_equals: { field, value: coerceConditionScalar(row.value) } };
        case 'in': {
            const values = row.value
                .split(',')
                .map((s) => s.trim())
                .filter(Boolean)
                .map(coerceConditionScalar);
            return { in: { field, values } };
        }
        case 'truthy':
            return { truthy: { field } };
        case 'falsy':
            return { not: { truthy: { field } } };
    }
}

/** Serializes editable AND rows into a canonical Rust [`ConditionExpr`] (or `null` if empty). */
export function serializeConditionRows(rows: SimpleConditionRow[]): ConditionExpr | null {
    const conditions = rows
        .map(serializeSimpleConditionRow)
        .filter((expr): expr is ConditionExpr => expr !== null);

    if (conditions.length === 0) return null;
    if (conditions.length === 1) return conditions[0];
    return { all: { conditions } };
}

/** Formats any Rust externally-tagged [`ConditionExpr`] into a concise human-readable summary. */
export function summarizeConditionExpr(cond: ConditionExpr | null | undefined): string | null {
    if (!cond || !isRecord(cond)) return null;

    if ('equals' in cond && isRecord(cond.equals) && typeof cond.equals.field === 'string') {
        return `${cond.equals.field} = ${String(cond.equals.value ?? '')}`;
    }
    if (
        'not_equals' in cond &&
        isRecord(cond.not_equals) &&
        typeof cond.not_equals.field === 'string'
    ) {
        return `${cond.not_equals.field} != ${String(cond.not_equals.value ?? '')}`;
    }
    if ('truthy' in cond && isRecord(cond.truthy) && typeof cond.truthy.field === 'string') {
        return `${cond.truthy.field} is set`;
    }
    if (
        'in' in cond &&
        isRecord(cond.in) &&
        typeof cond.in.field === 'string' &&
        Array.isArray(cond.in.values)
    ) {
        return `${cond.in.field} in [${cond.in.values.map((v) => String(v ?? '')).join(', ')}]`;
    }
    if ('all' in cond && isRecord(cond.all) && Array.isArray(cond.all.conditions)) {
        const parts = cond.all.conditions
            .map((c) => summarizeConditionExpr(c as ConditionExpr))
            .filter(Boolean);
        return parts.length > 0 ? parts.join(' & ') : null;
    }
    if ('any' in cond && isRecord(cond.any) && Array.isArray(cond.any.conditions)) {
        const parts = cond.any.conditions
            .map((c) => summarizeConditionExpr(c as ConditionExpr))
            .filter(Boolean);
        return parts.length > 0 ? parts.join(' | ') : null;
    }
    if ('not' in cond && isRecord(cond.not)) {
        const inner = cond.not as ConditionExpr;
        if ('truthy' in inner && isRecord(inner.truthy) && typeof inner.truthy.field === 'string') {
            return `${inner.truthy.field} is empty`;
        }
        const sub = summarizeConditionExpr(inner);
        return sub ? `not (${sub})` : null;
    }
    return null;
}
