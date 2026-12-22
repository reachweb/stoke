import * as React from 'react';
import { diffLines, diffWords, type Change } from 'diff';
import { ChevronDown, ChevronRight, Layers } from 'lucide-react';
import { FieldTypeIcon } from '@/components/fields/FieldTypeIcon';
import { cn } from '@/lib/utils';
import type { ResolvedFieldDef } from '@/types/blueprint';

export type DiffViewMode = 'side-by-side' | 'unified';
export type DiffTone = 'diff' | 'conflict';

export interface FieldDiffDescriptor {
    handle: string;
    label?: string;
    /** Blueprint fieldtype (e.g. `'text'`, `'textarea'`, `'markdown'`, `'aesop'`, `'replicator'`). */
    type?: string;
    leftValue: unknown;
    rightValue: unknown;
}

export interface FieldDiffViewerProps {
    fields: readonly FieldDiffDescriptor[];
    leftLabel: string;
    rightLabel: string;
    leftLegend?: string;
    rightLegend?: string;
    viewMode: DiffViewMode;
    /** `'diff'` (default) uses red/green removal/addition marks; `'conflict'` uses neutral solid/dashed underlines (`frame:o2iajxn4qe`). */
    tone?: DiffTone;
    /** Hide the top summary count + legend row when rendered by a parent header (`frame:o2iajxn4qe`). */
    hideSummaryBar?: boolean;
    /** Hide line-number gutters for compact prose conflict comparisons (`frame:o2iajxn4qe`). */
    hideLineNumbers?: boolean;
    /** Optional per-field chosen side (`'left' | 'right' | null`) to subtly dim the unchosen column. */
    selectedSides?: Readonly<Record<string, 'left' | 'right' | null | undefined>>;
    /** When `false` (default), hides identical fields and displays only differing fields. */
    showUnchangedFields?: boolean;
    /** Empty state copy when no fields differ. */
    emptyMessage?: string;
    /** Optional per-field action slot in the card header (e.g. `"✓ Keeping yours"` / `"• Not chosen yet"`). */
    renderFieldAction?: (field: FieldDiffDescriptor, diffCount: number) => React.ReactNode;
    /** Optional per-field footer rendered inside each card (e.g. `"Keep mine"` / `"Use latest"` buttons in `frame:o2iajxn4qe`). */
    renderFieldFooter?: (field: FieldDiffDescriptor) => React.ReactNode;
    /** Optional custom renderer for a side's value (e.g. `StatusChip` for `status` field). */
    renderSideValue?: (
        field: FieldDiffDescriptor,
        side: 'left' | 'right',
        value: unknown,
    ) => React.ReactNode | undefined;
    className?: string;
}

interface InlineToken {
    kind: 'equal' | 'removed' | 'added';
    value: string;
}

interface SideBySideRow {
    leftLineNo: number | null;
    rightLineNo: number | null;
    leftTokens: InlineToken[];
    rightTokens: InlineToken[];
    kind: 'equal' | 'modified' | 'removed' | 'added';
}

interface UnifiedRow {
    leftLineNo: number | null;
    rightLineNo: number | null;
    kind: 'equal' | 'removed' | 'added';
    tokens: InlineToken[];
}

interface UnchangedBlockSummary {
    id: string;
    type: string;
    label: string;
    preview: string;
}

interface FieldDiffAnalysis {
    changed: boolean;
    sideBySideRows: SideBySideRow[];
    unifiedRows: UnifiedRow[];
    unchangedBlocks: UnchangedBlockSummary[];
}

const FIELD_TYPE_LABELS: Record<string, string> = {
    text: 'Text',
    textarea: 'Textarea',
    markdown: 'Markdown',
    aesop: 'Rich text',
    replicator: 'Replicator',
    slug: 'Slug',
    number: 'Number',
    toggle: 'Toggle',
    select: 'Select',
    checkboxes: 'Checkboxes',
    date: 'Date',
    asset: 'Asset',
    entries: 'Entries',
    terms: 'Terms',
    link: 'Link',
    code: 'Code',
    color: 'Color',
    group: 'Group',
};

export function formatFieldTypeLabel(type?: string): string {
    if (!type) return 'Field';
    return FIELD_TYPE_LABELS[type.toLowerCase()] ?? `${type.charAt(0).toUpperCase()}${type.slice(1)}`;
}

function stableNormalize(value: unknown): unknown {
    if (value === undefined || value === null) return null;
    if (Array.isArray(value)) {
        return value.map((item) => stableNormalize(item));
    }
    if (typeof value === 'object') {
        const obj = value as Record<string, unknown>;
        const sorted: Record<string, unknown> = {};
        for (const key of Object.keys(obj).sort()) {
            sorted[key] = stableNormalize(obj[key]);
        }
        return sorted;
    }
    return value;
}

export function valuesDeepEqual(a: unknown, b: unknown): boolean {
    if (Object.is(a, b)) return true;
    return JSON.stringify(stableNormalize(a)) === JSON.stringify(stableNormalize(b));
}

function isAesopNodeArray(val: unknown): val is Array<Record<string, unknown>> {
    if (!Array.isArray(val)) return false;
    return val.every(
        (item) =>
            Boolean(item) &&
            typeof item === 'object' &&
            !Array.isArray(item) &&
            ((item as Record<string, unknown>).kind === 'prose' ||
                (item as Record<string, unknown>).kind === 'set'),
    );
}

function isReplicatorBlockArray(val: unknown): val is Array<Record<string, unknown>> {
    if (!Array.isArray(val)) return false;
    return val.every(
        (item) =>
            Boolean(item) &&
            typeof item === 'object' &&
            !Array.isArray(item) &&
            typeof (item as Record<string, unknown>).type === 'string' &&
            (typeof (item as Record<string, unknown>).id === 'string' ||
                typeof (item as Record<string, unknown>).enabled === 'boolean') &&
            (item as Record<string, unknown>).kind === undefined,
    );
}

function humanizeHandle(raw: string): string {
    return raw
        .replace(/[_-]+/g, ' ')
        .replace(/\b\w/g, (ch) => ch.toUpperCase());
}

/** Extracts readable plain text (preserving inline code in backticks) from a ProseMirror JSON node. */
function proseMirrorNodeToText(node: unknown): string {
    if (!node || typeof node !== 'object') return '';
    const record = node as Record<string, unknown>;
    const nodeType = typeof record.type === 'string' ? record.type : '';

    if (nodeType === 'text') {
        const text = typeof record.text === 'string' ? record.text : '';
        const marks = Array.isArray(record.marks) ? record.marks : [];
        const hasCodeMark = marks.some(
            (m) => m && typeof m === 'object' && (m as Record<string, unknown>).type === 'code',
        );
        return hasCodeMark ? `\`${text}\`` : text;
    }

    if (nodeType === 'hardBreak') {
        return '\n';
    }

    const content = Array.isArray(record.content) ? record.content : [];
    if (nodeType === 'doc') {
        return content.map((child) => proseMirrorNodeToText(child)).filter(Boolean).join('\n');
    }
    if (nodeType === 'bulletList' || nodeType === 'orderedList') {
        return content
            .map((item, idx) => {
                const prefix = nodeType === 'orderedList' ? `${idx + 1}. ` : '• ';
                return `${prefix}${proseMirrorNodeToText(item)}`;
            })
            .join('\n');
    }
    if (nodeType === 'codeBlock') {
        const inner = content.map((child) => proseMirrorNodeToText(child)).join('');
        return `\`\`\`\n${inner}\n\`\`\``;
    }

    const joined = content.map((child) => proseMirrorNodeToText(child)).join('');
    if (nodeType === 'heading') {
        const level =
            record.attrs && typeof (record.attrs as Record<string, unknown>).level === 'number'
                ? ((record.attrs as Record<string, unknown>).level as number)
                : 2;
        return `${'#'.repeat(Math.min(6, Math.max(1, level)))} ${joined}`;
    }
    return joined;
}

function serializeValueToLines(val: unknown): string[] {
    if (val === null || val === undefined) {
        return [];
    }
    if (typeof val === 'string') {
        if (val.length === 0) return [];
        return val.replace(/\r\n/g, '\n').split('\n');
    }
    if (typeof val === 'boolean' || typeof val === 'number') {
        return [String(val)];
    }
    if (Array.isArray(val)) {
        if (val.length === 0) return [];
        if (val.every((item) => typeof item === 'string' || typeof item === 'number')) {
            return [val.map(String).join(', ')];
        }
        return JSON.stringify(val, null, 2).split('\n');
    }
    if (typeof val === 'object') {
        const obj = val as Record<string, unknown>;
        if (typeof obj.kind === 'string' && ('url' in obj || 'entry_id' in obj || 'email' in obj)) {
            const parts: string[] = [];
            if (typeof obj.label === 'string' && obj.label.trim()) parts.push(obj.label.trim());
            const target = obj.url ?? obj.entry_id ?? obj.email;
            if (typeof target === 'string' && target.trim()) parts.push(target.trim());
            if (obj.new_tab) parts.push('(new tab)');
            return parts.length > 0 ? [parts.join(' — ')] : [];
        }
        return JSON.stringify(obj, null, 2).split('\n');
    }
    return [String(val)];
}

function formatBlockFields(type: string, values: Record<string, unknown>, enabled?: boolean): string[] {
    const header = `[${humanizeHandle(type)}${enabled === false ? ' (disabled)' : ''}]`;
    const lines = [header];
    for (const [key, val] of Object.entries(values)) {
        if (key === 'id' || key === 'type' || key === 'enabled') continue;
        const valLines = serializeValueToLines(val);
        if (valLines.length === 0) continue;
        if (valLines.length === 1) {
            lines.push(`${key}: ${valLines[0]}`);
        } else {
            lines.push(`${key}:`);
            for (const sub of valLines) {
                lines.push(`  ${sub}`);
            }
        }
    }
    return lines;
}

function splitDiffChunkLines(value: string): string[] {
    if (!value) return [];
    const lines = value.split('\n');
    if (lines.length > 0 && lines[lines.length - 1] === '') {
        lines.pop();
    }
    return lines;
}

function buildInlineWordTokens(
    leftLine: string,
    rightLine: string,
): { left: InlineToken[]; right: InlineToken[] } {
    const wordChanges: Change[] = diffWords(leftLine, rightLine);
    const left: InlineToken[] = [];
    const right: InlineToken[] = [];

    for (const change of wordChanges) {
        if (change.removed) {
            left.push({ kind: 'removed', value: change.value });
        } else if (change.added) {
            right.push({ kind: 'added', value: change.value });
        } else {
            left.push({ kind: 'equal', value: change.value });
            right.push({ kind: 'equal', value: change.value });
        }
    }

    return { left, right };
}

function computeLineDiffs(
    leftLines: string[],
    rightLines: string[],
): { sideBySideRows: SideBySideRow[]; unifiedRows: UnifiedRow[] } {
    const leftText = leftLines.length > 0 ? `${leftLines.join('\n')}\n` : '';
    const rightText = rightLines.length > 0 ? `${rightLines.join('\n')}\n` : '';

    const lineChanges = diffLines(leftText, rightText);
    const sideBySideRows: SideBySideRow[] = [];
    const unifiedRows: UnifiedRow[] = [];

    let leftNo = 1;
    let rightNo = 1;
    let idx = 0;

    while (idx < lineChanges.length) {
        const part = lineChanges[idx];
        const next = lineChanges[idx + 1];

        if (part.removed && next?.added) {
            const removedLines = splitDiffChunkLines(part.value);
            const addedLines = splitDiffChunkLines(next.value);
            const maxLen = Math.max(removedLines.length, addedLines.length);

            for (let i = 0; i < maxLen; i += 1) {
                const lLine = removedLines[i];
                const rLine = addedLines[i];

                if (lLine !== undefined && rLine !== undefined) {
                    const tokens = buildInlineWordTokens(lLine, rLine);
                    sideBySideRows.push({
                        leftLineNo: leftNo,
                        rightLineNo: rightNo,
                        leftTokens: tokens.left,
                        rightTokens: tokens.right,
                        kind: 'modified',
                    });
                    unifiedRows.push({
                        leftLineNo: leftNo,
                        rightLineNo: null,
                        kind: 'removed',
                        tokens: tokens.left,
                    });
                    unifiedRows.push({
                        leftLineNo: null,
                        rightLineNo: rightNo,
                        kind: 'added',
                        tokens: tokens.right,
                    });
                    leftNo += 1;
                    rightNo += 1;
                } else if (lLine !== undefined) {
                    const tokens: InlineToken[] = [{ kind: 'removed', value: lLine }];
                    sideBySideRows.push({
                        leftLineNo: leftNo,
                        rightLineNo: null,
                        leftTokens: tokens,
                        rightTokens: [],
                        kind: 'removed',
                    });
                    unifiedRows.push({
                        leftLineNo: leftNo,
                        rightLineNo: null,
                        kind: 'removed',
                        tokens,
                    });
                    leftNo += 1;
                } else if (rLine !== undefined) {
                    const tokens: InlineToken[] = [{ kind: 'added', value: rLine }];
                    sideBySideRows.push({
                        leftLineNo: null,
                        rightLineNo: rightNo,
                        leftTokens: [],
                        rightTokens: tokens,
                        kind: 'added',
                    });
                    unifiedRows.push({
                        leftLineNo: null,
                        rightLineNo: rightNo,
                        kind: 'added',
                        tokens,
                    });
                    rightNo += 1;
                }
            }

            idx += 2;
            continue;
        }

        const chunkLines = splitDiffChunkLines(part.value);
        if (part.removed) {
            for (const line of chunkLines) {
                const tokens: InlineToken[] = [{ kind: 'removed', value: line }];
                sideBySideRows.push({
                    leftLineNo: leftNo,
                    rightLineNo: null,
                    leftTokens: tokens,
                    rightTokens: [],
                    kind: 'removed',
                });
                unifiedRows.push({
                    leftLineNo: leftNo,
                    rightLineNo: null,
                    kind: 'removed',
                    tokens,
                });
                leftNo += 1;
            }
        } else if (part.added) {
            for (const line of chunkLines) {
                const tokens: InlineToken[] = [{ kind: 'added', value: line }];
                sideBySideRows.push({
                    leftLineNo: null,
                    rightLineNo: rightNo,
                    leftTokens: [],
                    rightTokens: tokens,
                    kind: 'added',
                });
                unifiedRows.push({
                    leftLineNo: null,
                    rightLineNo: rightNo,
                    kind: 'added',
                    tokens,
                });
                rightNo += 1;
            }
        } else {
            for (const line of chunkLines) {
                const tokens: InlineToken[] = [{ kind: 'equal', value: line }];
                sideBySideRows.push({
                    leftLineNo: leftNo,
                    rightLineNo: rightNo,
                    leftTokens: tokens,
                    rightTokens: tokens,
                    kind: 'equal',
                });
                unifiedRows.push({
                    leftLineNo: leftNo,
                    rightLineNo: rightNo,
                    kind: 'equal',
                    tokens,
                });
                leftNo += 1;
                rightNo += 1;
            }
        }

        idx += 1;
    }

    return { sideBySideRows, unifiedRows };
}

function analyzeFieldDiff(field: FieldDiffDescriptor): FieldDiffAnalysis {
    const changed = !valuesDeepEqual(field.leftValue, field.rightValue);
    const unchangedBlocks: UnchangedBlockSummary[] = [];

    // Aesop structured rich-text field: separate prose from unchanged inline block sets.
    if (
        field.type === 'aesop' ||
        (isAesopNodeArray(field.leftValue) && isAesopNodeArray(field.rightValue))
    ) {
        const leftNodes = isAesopNodeArray(field.leftValue) ? field.leftValue : [];
        const rightNodes = isAesopNodeArray(field.rightValue) ? field.rightValue : [];

        const rightSetsById = new Map<string, Record<string, unknown>>();
        for (const node of rightNodes) {
            if (node.kind === 'set' && typeof node.id === 'string') {
                rightSetsById.set(node.id, node);
            }
        }

        const unchangedSetIds = new Set<string>();
        for (const node of leftNodes) {
            if (node.kind === 'set' && typeof node.id === 'string') {
                const counterpart = rightSetsById.get(node.id);
                if (counterpart && valuesDeepEqual(node, counterpart)) {
                    unchangedSetIds.add(node.id);
                    const bType = typeof node.type === 'string' ? node.type : 'block';
                    const values =
                        node.values && typeof node.values === 'object' && !Array.isArray(node.values)
                            ? (node.values as Record<string, unknown>)
                            : {};
                    unchangedBlocks.push({
                        id: node.id,
                        type: bType,
                        label: humanizeHandle(bType),
                        preview: formatBlockFields(bType, values, node.enabled !== false).join('\n'),
                    });
                }
            }
        }

        const extractAesopLines = (nodes: Array<Record<string, unknown>>): string[] => {
            const out: string[] = [];
            for (const node of nodes) {
                if (node.kind === 'prose') {
                    const text = proseMirrorNodeToText(node.node);
                    if (text.trim()) {
                        out.push(...text.split('\n'));
                    }
                } else if (node.kind === 'set') {
                    const id = typeof node.id === 'string' ? node.id : '';
                    if (id && unchangedSetIds.has(id)) {
                        continue;
                    }
                    const bType = typeof node.type === 'string' ? node.type : 'block';
                    const values =
                        node.values && typeof node.values === 'object' && !Array.isArray(node.values)
                            ? (node.values as Record<string, unknown>)
                            : {};
                    out.push(...formatBlockFields(bType, values, node.enabled !== false));
                }
            }
            return out;
        };

        const { sideBySideRows, unifiedRows } = computeLineDiffs(
            extractAesopLines(leftNodes),
            extractAesopLines(rightNodes),
        );

        return { changed, sideBySideRows, unifiedRows, unchangedBlocks };
    }

    // Replicator modular block stack: collapse unchanged blocks by `id`.
    if (
        field.type === 'replicator' ||
        (isReplicatorBlockArray(field.leftValue) && isReplicatorBlockArray(field.rightValue))
    ) {
        const leftBlocks = isReplicatorBlockArray(field.leftValue) ? field.leftValue : [];
        const rightBlocks = isReplicatorBlockArray(field.rightValue) ? field.rightValue : [];

        const rightById = new Map<string, Record<string, unknown>>();
        for (const blk of rightBlocks) {
            if (typeof blk.id === 'string') {
                rightById.set(blk.id, blk);
            }
        }

        const unchangedIds = new Set<string>();
        for (const blk of leftBlocks) {
            if (typeof blk.id === 'string') {
                const counterpart = rightById.get(blk.id);
                if (counterpart && valuesDeepEqual(blk, counterpart)) {
                    unchangedIds.add(blk.id);
                    const bType = typeof blk.type === 'string' ? blk.type : 'block';
                    unchangedBlocks.push({
                        id: blk.id,
                        type: bType,
                        label: humanizeHandle(bType),
                        preview: formatBlockFields(bType, blk, blk.enabled !== false).join('\n'),
                    });
                }
            }
        }

        const extractReplicatorLines = (blocks: Array<Record<string, unknown>>): string[] => {
            const out: string[] = [];
            for (const blk of blocks) {
                const id = typeof blk.id === 'string' ? blk.id : '';
                if (id && unchangedIds.has(id)) continue;
                const bType = typeof blk.type === 'string' ? blk.type : 'block';
                out.push(...formatBlockFields(bType, blk, blk.enabled !== false));
            }
            return out;
        };

        const { sideBySideRows, unifiedRows } = computeLineDiffs(
            extractReplicatorLines(leftBlocks),
            extractReplicatorLines(rightBlocks),
        );

        return { changed, sideBySideRows, unifiedRows, unchangedBlocks };
    }

    const leftLines = serializeValueToLines(field.leftValue);
    const rightLines = serializeValueToLines(field.rightValue);
    const { sideBySideRows, unifiedRows } = computeLineDiffs(leftLines, rightLines);

    return { changed, sideBySideRows, unifiedRows, unchangedBlocks };
}

/**
 * Builds ordered [`FieldDiffDescriptor`] items comparing two entry snapshots (`left` vs `right`),
 * respecting Blueprint field order and including `body_markdown` when present on either side.
 */
export function buildEntryFieldDiffs(params: {
    leftData: Record<string, unknown>;
    rightData: Record<string, unknown>;
    leftBodyMarkdown?: string | null;
    rightBodyMarkdown?: string | null;
    blueprintFields?: readonly ResolvedFieldDef[];
}): FieldDiffDescriptor[] {
    const { leftData, rightData, leftBodyMarkdown, rightBodyMarkdown, blueprintFields = [] } = params;

    const fieldByHandle = new Map<string, ResolvedFieldDef>();
    const orderedHandles: string[] = [];

    for (const f of blueprintFields) {
        if (f.handle === 'slug') continue;
        fieldByHandle.set(f.handle, f);
        orderedHandles.push(f.handle);
    }

    const extraHandles = new Set<string>([
        ...Object.keys(leftData ?? {}),
        ...Object.keys(rightData ?? {}),
    ]);
    for (const key of Array.from(extraHandles).sort()) {
        if (key === 'slug' || fieldByHandle.has(key)) continue;
        orderedHandles.push(key);
    }

    const descriptors: FieldDiffDescriptor[] = orderedHandles.map((handle) => {
        const def = fieldByHandle.get(handle);
        return {
            handle,
            label: def?.display ?? humanizeHandle(handle),
            type: def?.type,
            leftValue: leftData?.[handle] ?? null,
            rightValue: rightData?.[handle] ?? null,
        };
    });

    const leftBody = (leftBodyMarkdown ?? '').trimEnd();
    const rightBody = (rightBodyMarkdown ?? '').trimEnd();
    if (leftBody.length > 0 || rightBody.length > 0) {
        descriptors.push({
            handle: 'body_markdown',
            label: 'Body',
            type: 'markdown',
            leftValue: leftBody,
            rightValue: rightBody,
        });
    }

    return descriptors;
}

/** Renders inline code segments (`\`select\``) cleanly inside tokenized diff runs. */
function renderTextWithInlineCode(text: string): React.ReactNode {
    if (!text.includes('`')) {
        return text;
    }
    const parts = text.split(/(`[^`]+`)/g);
    return parts.map((segment, idx) => {
        if (segment.startsWith('`') && segment.endsWith('`') && segment.length > 2) {
            return (
                <code
                    key={idx}
                    className="rounded-sm border border-border bg-subtle px-1 py-0.5 font-mono text-[11px] text-ink"
                >
                    {segment.slice(1, -1)}
                </code>
            );
        }
        return <React.Fragment key={idx}>{segment}</React.Fragment>;
    });
}

function renderTokenStream(
    tokens: readonly InlineToken[],
    tone: DiffTone = 'diff',
): React.ReactNode {
    if (tokens.length === 0) {
        return <span className="text-ink-disabled">—</span>;
    }
    return tokens.map((tok, idx) => {
        if (tok.kind === 'removed') {
            if (tone === 'conflict') {
                return (
                    <span
                        key={idx}
                        data-conflict-token="yours"
                        className="border-b-2 border-signal-strong pb-[1px] font-medium text-ink"
                    >
                        {renderTextWithInlineCode(tok.value)}
                    </span>
                );
            }
            return (
                <del
                    key={idx}
                    className="rounded-[3px] bg-danger-soft px-0.5 text-danger line-through decoration-danger/70"
                >
                    {renderTextWithInlineCode(tok.value)}
                </del>
            );
        }
        if (tok.kind === 'added') {
            if (tone === 'conflict') {
                return (
                    <span
                        key={idx}
                        data-conflict-token="latest"
                        className="border-b-2 border-dashed border-ink-secondary pb-[1px] font-medium text-ink"
                    >
                        {renderTextWithInlineCode(tok.value)}
                    </span>
                );
            }
            return (
                <ins
                    key={idx}
                    className="rounded-[3px] bg-published-soft px-0.5 text-published underline decoration-published/70 underline-offset-2"
                >
                    {renderTextWithInlineCode(tok.value)}
                </ins>
            );
        }
        return <React.Fragment key={idx}>{renderTextWithInlineCode(tok.value)}</React.Fragment>;
    });
}

/**
 * Computes a single inline word diff between `previousValue` and `currentValue` for T5.8
 * translation change review (`frame:026ak1gury`), showing removed and added phrases inline
 * with both color and strikethrough/underline cues (never color alone).
 */
export function InlineOriginDiff({
    previousValue,
    currentValue,
    className,
}: {
    previousValue: unknown;
    currentValue: unknown;
    className?: string;
}) {
    const prevText = React.useMemo(() => {
        if (isAesopNodeArray(previousValue)) {
            return previousValue
                .map((node) =>
                    node.kind === 'prose'
                        ? proseMirrorNodeToText(node.node)
                        : formatBlockFields(
                              typeof node.type === 'string' ? node.type : 'block',
                              (node.values as Record<string, unknown>) ?? {},
                              node.enabled !== false,
                          ).join('\n'),
                )
                .filter(Boolean)
                .join('\n\n');
        }
        return serializeValueToLines(previousValue).join('\n');
    }, [previousValue]);

    const currText = React.useMemo(() => {
        if (isAesopNodeArray(currentValue)) {
            return currentValue
                .map((node) =>
                    node.kind === 'prose'
                        ? proseMirrorNodeToText(node.node)
                        : formatBlockFields(
                              typeof node.type === 'string' ? node.type : 'block',
                              (node.values as Record<string, unknown>) ?? {},
                              node.enabled !== false,
                          ).join('\n'),
                )
                .filter(Boolean)
                .join('\n\n');
        }
        return serializeValueToLines(currentValue).join('\n');
    }, [currentValue]);

    const parts = React.useMemo(() => diffWords(prevText, currText), [prevText, currText]);

    if (!prevText && !currText) {
        return <span className="text-xs text-ink-disabled">—</span>;
    }

    return (
        <div
            data-inline-origin-diff=""
            className={cn(
                'break-words whitespace-pre-wrap text-[13.5px] leading-relaxed text-ink',
                className,
            )}
        >
            {parts.map((part, idx) => {
                if (part.removed) {
                    return (
                        <del
                            key={idx}
                            className="rounded-[3px] bg-danger-soft px-0.5 text-danger line-through decoration-danger/70"
                        >
                            {renderTextWithInlineCode(part.value)}
                        </del>
                    );
                }
                if (part.added) {
                    return (
                        <ins
                            key={idx}
                            className="rounded-[3px] bg-published-soft px-0.5 text-published underline decoration-published/70 underline-offset-2"
                        >
                            {renderTextWithInlineCode(part.value)}
                        </ins>
                    );
                }
                return <React.Fragment key={idx}>{renderTextWithInlineCode(part.value)}</React.Fragment>;
            })}
        </div>
    );
}

/** Counts distinct diff hunks within an analyzed field for badge labels (`1 diff`, `2 diffs`). */
export function countFieldDiffHunks(field: FieldDiffDescriptor): number {
    const analysis = analyzeFieldDiff(field);
    if (!analysis.changed) return 0;
    let hunks = 0;
    for (const row of analysis.sideBySideRows) {
        if (row.kind === 'equal') continue;
        if (row.kind === 'modified') {
            const leftRemoved = row.leftTokens.filter((t) => t.kind === 'removed').length;
            const rightAdded = row.rightTokens.filter((t) => t.kind === 'added').length;
            hunks += Math.max(leftRemoved, rightAdded, 1);
        } else {
            hunks += 1;
        }
    }
    return Math.max(1, hunks);
}

function UnchangedBlocksFooter({ blocks }: { blocks: readonly UnchangedBlockSummary[] }) {
    const [expanded, setExpanded] = React.useState(false);
    if (blocks.length === 0) return null;

    const names = Array.from(new Set(blocks.map((b) => b.label))).join(', ');
    const summaryLabel = `${blocks.length} unchanged ${blocks.length === 1 ? 'block' : 'blocks'}: ${names}`;

    return (
        <div className="border-t border-border bg-subtle/40">
            <button
                type="button"
                onClick={() => setExpanded((prev) => !prev)}
                aria-expanded={expanded}
                className="flex w-full items-center gap-1.5 px-3 py-1.5 text-left text-xs text-ink-muted transition-colors hover:bg-subtle hover:text-ink-secondary cursor-pointer"
            >
                {expanded ? (
                    <ChevronDown className="h-3.5 w-3.5 shrink-0" strokeWidth={1.5} aria-hidden="true" />
                ) : (
                    <ChevronRight className="h-3.5 w-3.5 shrink-0" strokeWidth={1.5} aria-hidden="true" />
                )}
                <Layers className="h-3 w-3 shrink-0" strokeWidth={1.5} aria-hidden="true" />
                <span>{summaryLabel}</span>
            </button>
            {expanded && (
                <div className="space-y-2 border-t border-border bg-surface px-3 py-2.5">
                    {blocks.map((blk) => (
                        <pre
                            key={blk.id}
                            className="overflow-x-auto rounded-sm border border-border bg-subtle/60 px-2.5 py-2 font-mono text-[11px] leading-relaxed text-ink-secondary"
                        >
                            {blk.preview}
                        </pre>
                    ))}
                </div>
            )}
        </div>
    );
}

/**
 * Reusable per-field Side-by-Side & Unified Diff Viewer (`T5.5`, designed for reuse in `T5.3`,
 * `T5.7`, and `T5.8`), matching Paraframe `frame:gf41rk97bi`.
 */
export function FieldDiffViewer({
    fields,
    leftLabel,
    rightLabel,
    leftLegend,
    rightLegend,
    viewMode,
    tone = 'diff',
    hideSummaryBar = false,
    hideLineNumbers = false,
    selectedSides,
    showUnchangedFields = false,
    emptyMessage = 'No fields differ between these snapshots.',
    renderFieldAction,
    renderFieldFooter,
    renderSideValue,
    className,
}: FieldDiffViewerProps) {
    const analyzed = React.useMemo(
        () =>
            fields.map((field) => {
                const analysis = analyzeFieldDiff(field);
                let hunkCount = 0;
                if (analysis.changed) {
                    for (const row of analysis.sideBySideRows) {
                        if (row.kind === 'equal') continue;
                        if (row.kind === 'modified') {
                            const leftRemoved = row.leftTokens.filter(
                                (t) => t.kind === 'removed',
                            ).length;
                            const rightAdded = row.rightTokens.filter(
                                (t) => t.kind === 'added',
                            ).length;
                            hunkCount += Math.max(leftRemoved, rightAdded, 1);
                        } else {
                            hunkCount += 1;
                        }
                    }
                    hunkCount = Math.max(1, hunkCount);
                }
                return { field, analysis, hunkCount };
            }),
        [fields],
    );

    const visibleItems = React.useMemo(
        () => (showUnchangedFields ? analyzed : analyzed.filter((item) => item.analysis.changed)),
        [analyzed, showUnchangedFields],
    );

    const diffCount = React.useMemo(
        () => analyzed.filter((item) => item.analysis.changed).length,
        [analyzed],
    );

    if (visibleItems.length === 0) {
        return (
            <div
                data-field-diff-viewer=""
                data-view-mode={viewMode}
                className={cn(
                    'rounded-md border border-border bg-surface p-6 text-center text-sm text-ink-muted',
                    className,
                )}
            >
                {emptyMessage}
            </div>
        );
    }

    return (
        <div
            data-field-diff-viewer=""
            data-view-mode={viewMode}
            data-diff-tone={tone}
            className={cn('space-y-3', className)}
        >
            {/* Summary Count + Color-Coded Legend (`frame:gf41rk97bi`, `frame:o2iajxn4qe`) */}
            {!hideSummaryBar && (
                <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                    <span className="font-medium text-ink tabular-nums">
                        {diffCount} {diffCount === 1 ? 'field differs' : 'fields differ'}
                    </span>
                    <div className="flex items-center gap-2">
                        {tone === 'conflict' ? (
                            <>
                                <span className="border-b-2 border-signal-strong pb-[1px] text-[11px] font-medium text-ink">
                                    {leftLegend ?? 'Only in yours'}
                                </span>
                                <span className="border-b-2 border-dashed border-ink-secondary pb-[1px] text-[11px] font-medium text-ink">
                                    {rightLegend ?? 'Only in latest'}
                                </span>
                            </>
                        ) : (
                            <>
                                <span className="rounded-sm bg-danger-soft px-1.5 py-0.5 text-[11px] font-medium text-danger line-through decoration-danger/70">
                                    {leftLegend ?? `Only in ${leftLabel}`}
                                </span>
                                <span className="rounded-sm bg-published-soft px-1.5 py-0.5 text-[11px] font-medium text-published underline decoration-published/70 underline-offset-2">
                                    {rightLegend ?? `Only in ${rightLabel}`}
                                </span>
                            </>
                        )}
                    </div>
                </div>
            )}

            {/* Per-Field Diff Cards */}
            {visibleItems.map(({ field, analysis, hunkCount }) => {
                const chosenSide = selectedSides?.[field.handle] ?? null;
                const customLeft = renderSideValue?.(field, 'left', field.leftValue);
                const customRight = renderSideValue?.(field, 'right', field.rightValue);
                const hasCustomSides = customLeft !== undefined || customRight !== undefined;

                return (
                    <article
                        key={field.handle}
                        data-diff-field={field.handle}
                        className="overflow-hidden rounded-md border border-border bg-surface shadow-sm"
                    >
                        {/* Field Card Header */}
                        <div className="flex items-center justify-between gap-2 border-b border-border bg-subtle/60 px-3 py-2">
                            <div className="flex min-w-0 items-center gap-2">
                                <FieldTypeIcon type={field.type ?? 'text'} />
                                <span className="truncate font-mono text-xs font-semibold text-ink">
                                    {field.handle}
                                </span>
                                <span className="text-xs text-ink-muted">
                                    {formatFieldTypeLabel(field.type)}
                                </span>
                                {tone === 'conflict' && hunkCount > 0 && (
                                    <span className="rounded-sm border border-border bg-surface px-1.5 py-0.5 font-mono text-[10.5px] text-ink-secondary tabular-nums">
                                        {hunkCount} {hunkCount === 1 ? 'diff' : 'diffs'}
                                    </span>
                                )}
                            </div>
                            <div className="flex shrink-0 items-center gap-2">
                                {renderFieldAction?.(field, hunkCount)}
                            </div>
                        </div>

                        {viewMode === 'side-by-side' ? (
                            <div>
                                <div className="grid grid-cols-2 divide-x divide-border border-b border-border bg-surface text-[11px] font-medium text-ink-muted">
                                    <div className="truncate px-3 py-1.5">{leftLabel}</div>
                                    <div className="truncate px-3 py-1.5">{rightLabel}</div>
                                </div>

                                {hasCustomSides ? (
                                    <div className="grid grid-cols-2 divide-x divide-border text-[13px]">
                                        <div
                                            className={cn(
                                                'px-3 py-2.5',
                                                chosenSide === 'right' && 'opacity-60',
                                            )}
                                        >
                                            {customLeft ?? (
                                                <span className="text-ink-disabled">—</span>
                                            )}
                                        </div>
                                        <div
                                            className={cn(
                                                'px-3 py-2.5',
                                                chosenSide === 'left' && 'opacity-60',
                                            )}
                                        >
                                            {customRight ?? (
                                                <span className="text-ink-disabled">—</span>
                                            )}
                                        </div>
                                    </div>
                                ) : (
                                    <div className="divide-y divide-border-row text-[12.5px] leading-relaxed">
                                        {analysis.sideBySideRows.length > 0 ? (
                                            analysis.sideBySideRows.map((row, rIdx) => (
                                                <div
                                                    key={rIdx}
                                                    className="grid grid-cols-2 divide-x divide-border"
                                                >
                                                    <div
                                                        className={cn(
                                                            'flex min-w-0 gap-2.5 px-3 py-2',
                                                            chosenSide === 'right' &&
                                                                'text-ink-muted opacity-65',
                                                        )}
                                                    >
                                                        {!hideLineNumbers && (
                                                            <span className="w-5 shrink-0 select-none text-right font-mono text-[11px] text-ink-muted tabular-nums">
                                                                {row.leftLineNo ?? ''}
                                                            </span>
                                                        )}
                                                        <div className="min-w-0 flex-1 break-words whitespace-pre-wrap text-ink">
                                                            {renderTokenStream(
                                                                row.leftTokens,
                                                                tone,
                                                            )}
                                                        </div>
                                                    </div>
                                                    <div
                                                        className={cn(
                                                            'flex min-w-0 gap-2.5 px-3 py-2',
                                                            chosenSide === 'left' &&
                                                                'text-ink-muted opacity-65',
                                                        )}
                                                    >
                                                        {!hideLineNumbers && (
                                                            <span className="w-5 shrink-0 select-none text-right font-mono text-[11px] text-ink-muted tabular-nums">
                                                                {row.rightLineNo ?? ''}
                                                            </span>
                                                        )}
                                                        <div className="min-w-0 flex-1 break-words whitespace-pre-wrap text-ink">
                                                            {renderTokenStream(
                                                                row.rightTokens,
                                                                tone,
                                                            )}
                                                        </div>
                                                    </div>
                                                </div>
                                            ))
                                        ) : (
                                            <div className="px-3 py-2.5 text-xs text-ink-muted">
                                                No textual differences in prose.
                                            </div>
                                        )}
                                    </div>
                                )}
                            </div>
                        ) : (
                            <div className="divide-y divide-border-row text-[12.5px] leading-relaxed">
                                {analysis.unifiedRows.length > 0 ? (
                                    analysis.unifiedRows.map((row, rIdx) => (
                                        <div
                                            key={rIdx}
                                            className={cn(
                                                'flex min-w-0 items-start gap-2 px-3 py-1.5',
                                                tone === 'diff' &&
                                                    row.kind === 'removed' &&
                                                    'bg-danger-soft/45',
                                                tone === 'diff' &&
                                                    row.kind === 'added' &&
                                                    'bg-published-soft/45',
                                            )}
                                        >
                                            {!hideLineNumbers && (
                                                <>
                                                    <span className="w-5 shrink-0 select-none text-right font-mono text-[11px] text-ink-muted tabular-nums">
                                                        {row.leftLineNo ?? ''}
                                                    </span>
                                                    <span className="w-5 shrink-0 select-none text-right font-mono text-[11px] text-ink-muted tabular-nums">
                                                        {row.rightLineNo ?? ''}
                                                    </span>
                                                </>
                                            )}
                                            <span
                                                aria-hidden="true"
                                                className={cn(
                                                    'w-3 shrink-0 select-none text-center font-mono text-xs font-semibold',
                                                    row.kind === 'removed' &&
                                                        (tone === 'conflict'
                                                            ? 'text-signal-strong'
                                                            : 'text-danger'),
                                                    row.kind === 'added' &&
                                                        (tone === 'conflict'
                                                            ? 'text-ink-secondary'
                                                            : 'text-published'),
                                                    row.kind === 'equal' && 'text-ink-disabled',
                                                )}
                                            >
                                                {row.kind === 'removed'
                                                    ? '-'
                                                    : row.kind === 'added'
                                                      ? '+'
                                                      : ' '}
                                            </span>
                                            <div className="min-w-0 flex-1 break-words whitespace-pre-wrap text-ink">
                                                {renderTokenStream(row.tokens, tone)}
                                            </div>
                                        </div>
                                    ))
                                ) : (
                                    <div className="px-3 py-2.5 text-xs text-ink-muted">
                                        No textual differences in prose.
                                    </div>
                                )}
                            </div>
                        )}

                        {renderFieldFooter?.(field)}
                        <UnchangedBlocksFooter blocks={analysis.unchangedBlocks} />
                    </article>
                );
            })}
        </div>
    );
}
