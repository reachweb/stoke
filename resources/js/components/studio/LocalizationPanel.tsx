/**
 * Entry Meta Inspector Multi-Site Localization Panel & Translation Changes Review Drawer (`T5.8`).
 *
 * Strictly implements Paraframe `frame:1wo4w6opw7` (Entry Editor: French localization) and
 * `frame:026ak1gury` (Entry Editor: review translation changes) using Stoke's real `shadcn/ui`
 * primitives, `FieldDiffViewer`'s `InlineOriginDiff`, and 3-layer CSS tokens (zero hardcoded hex).
 */

import * as React from 'react';
import { Link } from '@inertiajs/react';
import {
    AlertTriangle,
    ArrowUpRight,
    CheckCircle2,
    Copy,
    Diff,
    Globe2,
    Languages,
    Loader2,
    Plus,
    X,
} from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import { FieldTypeIcon } from '@/components/fields/FieldTypeIcon';
import {
    formatFieldTypeLabel,
    InlineOriginDiff,
} from '@/components/studio/FieldDiffViewer';
import { StatusChip } from '@/components/studio/StatusChip';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Kbd } from '@/components/ui/kbd';
import { Sheet, SheetContent, SheetDescription, SheetTitle } from '@/components/ui/sheet';
import { Textarea } from '@/components/ui/textarea';
import { cn } from '@/lib/utils';
import type {
    EntryLocale,
    EntryLocalizationMeta,
    OutdatedFieldDiff,
} from '@/types/blueprint';

export interface LocalizationPanelProps {
    locales: readonly EntryLocale[];
    localization?: EntryLocalizationMeta | null;
    canLocalize?: boolean;
    localizingSite?: string | null;
    onLocalizeSite: (targetSite: string) => void | Promise<void>;
    onOpenReviewChanges?: () => void;
    /** Enables the AI "Draft missing locales" trigger (`frame:gwlp7turlq`, `frame:y09kmyp1b6`). */
    aiTranslateEnabled?: boolean;
    draftOnlyPolicy?: boolean;
    draftingMissingLocales?: boolean;
    onDraftMissingLocales?: () => void | Promise<void>;
    /** Zero-API-key fallback copying a site-identified `translate_missing_locales` MCP prompt. */
    onCopyTranslateMcpPrompt?: () => void | Promise<void>;
    className?: string;
}

/**
 * Multi-Site Localizations card rendered in the Entry Meta Inspector (`frame:1wo4w6opw7`,
 * `frame:gwlp7turlq`, `frame:y09kmyp1b6`):
 * - Displays `Translated`, `Published`, `Missing` (with `+ Localize`), and `Outdated vs. Origin`
 *   status indicators per configured site.
 * - Shows an inset amber warning card with `"Review changes"` when origin `localizable: true`
 *   fields have changed since the translator's last review.
 * - Shows a quiet full-width AI `"Draft missing locales (N)"` action when built-in AI translation
 *   is enabled and at least one locale is missing.
 */
export function LocalizationPanel({
    locales,
    localization,
    canLocalize = true,
    localizingSite = null,
    onLocalizeSite,
    onOpenReviewChanges,
    aiTranslateEnabled = false,
    draftOnlyPolicy = true,
    draftingMissingLocales = false,
    onDraftMissingLocales,
    onCopyTranslateMcpPrompt,
    className,
}: LocalizationPanelProps) {
    if (locales.length === 0) {
        return null;
    }

    const localizedCount = locales.filter((loc) => Boolean(loc.entryId)).length;
    const missingCount = locales.length - localizedCount;
    const outdatedFields = localization?.outdatedFields ?? [];
    const hasOutdated = Boolean(localization?.isLocalized && outdatedFields.length > 0);
    const originCode = localization?.originCode ?? 'EN';
    const originRelative = localization?.originUpdatedRelative ?? 'recently';

    return (
        <div
            data-testid="localization-panel"
            className={cn(
                'space-y-3 rounded-md border border-border bg-surface p-3',
                className,
            )}
        >
            {/* Section Header (`frame:1wo4w6opw7`: Globe + Localizations + `2 / 3 sites`) */}
            <div className="flex items-center justify-between gap-2">
                <div className="flex items-center gap-1.5 text-[13px] font-semibold text-ink">
                    <Globe2
                        className="h-3.5 w-3.5 text-ink-muted"
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                    <span>Localizations</span>
                </div>
                <span className="font-mono text-xs text-ink-muted tabular-nums">
                    {localizedCount} / {locales.length}{' '}
                    {locales.length === 1 ? 'site' : 'sites'}
                </span>
            </div>

            {/* Per-Site Rows */}
            <div className="space-y-1.5">
                {locales.map((loc) => {
                    const exists = Boolean(loc.entryId);
                    const isPublished = loc.status === 'published';
                    const isBusy = localizingSite === loc.site;

                    return (
                        <div
                            key={loc.site}
                            data-testid={`localization-row-${loc.site}`}
                            className={cn(
                                'flex items-center justify-between gap-2 rounded-md px-2 py-1.5 text-[13px]',
                                loc.isCurrent && 'bg-subtle',
                            )}
                        >
                            <div className="flex min-w-0 items-center gap-1.5">
                                <span className="font-mono text-[11px] font-semibold text-ink-secondary">
                                    {loc.code}
                                </span>
                                <span className="text-ink-disabled" aria-hidden="true">
                                    ·
                                </span>
                                <span className="truncate font-medium text-ink">{loc.name}</span>
                            </div>

                            <div className="flex shrink-0 items-center gap-1.5">
                                {loc.isOrigin && (
                                    <span className="rounded-sm border border-border bg-surface px-1.5 py-0.5 text-[10.5px] font-medium text-ink-muted">
                                        Origin
                                    </span>
                                )}
                                {loc.isCurrent && !loc.isOrigin && (
                                    <span className="rounded-sm border border-border bg-surface px-1.5 py-0.5 text-[10.5px] font-medium text-ink-secondary">
                                        Current
                                    </span>
                                )}

                                {!exists ? (
                                    <>
                                        <span className="text-[11px] text-ink-muted">Missing</span>
                                        {canLocalize && (
                                            <button
                                                type="button"
                                                disabled={Boolean(localizingSite) || draftingMissingLocales}
                                                data-testid={`localize-btn-${loc.site}`}
                                                onClick={() => void onLocalizeSite(loc.site)}
                                                className="inline-flex h-6 items-center gap-1 rounded-sm border border-border-strong bg-surface px-2 text-[11px] font-medium text-ink transition-colors hover:bg-subtle disabled:cursor-not-allowed disabled:opacity-50 cursor-pointer"
                                            >
                                                <Plus
                                                    className="h-3 w-3"
                                                    strokeWidth={1.75}
                                                    aria-hidden="true"
                                                />
                                                <span>{isBusy ? 'Creating…' : 'Localize'}</span>
                                            </button>
                                        )}
                                    </>
                                ) : loc.isOrigin ? (
                                    <span className="inline-flex items-center gap-1">
                                        <StatusChip
                                            status={loc.status ?? 'draft'}
                                            variant="pill"
                                            size="sm"
                                        />
                                        {loc.editUrl && !loc.isCurrent && (
                                            <Link
                                                href={loc.editUrl}
                                                aria-label={`Open ${loc.name} origin`}
                                                className="inline-flex h-5 w-5 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-ink"
                                            >
                                                <ArrowUpRight
                                                    className="h-3.5 w-3.5"
                                                    strokeWidth={1.75}
                                                    aria-hidden="true"
                                                />
                                            </Link>
                                        )}
                                    </span>
                                ) : loc.outdatedCount && loc.outdatedCount > 0 && !loc.isCurrent ? (
                                    loc.editUrl ? (
                                        <Link
                                            href={loc.editUrl}
                                            className="inline-flex items-center gap-1 rounded-sm border border-warning-border bg-warning-soft px-2 py-0.5 text-[11px] font-medium text-draft transition-opacity hover:opacity-85"
                                        >
                                            <AlertTriangle
                                                className="h-3 w-3"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                            <span>Outdated ({loc.outdatedCount})</span>
                                        </Link>
                                    ) : (
                                        <span className="inline-flex items-center gap-1 rounded-sm border border-warning-border bg-warning-soft px-2 py-0.5 text-[11px] font-medium text-draft">
                                            <AlertTriangle
                                                className="h-3 w-3"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                            <span>Outdated ({loc.outdatedCount})</span>
                                        </span>
                                    )
                                ) : isPublished ? (
                                    loc.editUrl && !loc.isCurrent ? (
                                        <Link
                                            href={loc.editUrl}
                                            className="inline-flex items-center gap-1 rounded-sm border border-published/25 bg-published-soft px-2 py-0.5 text-[11px] font-medium text-published transition-opacity hover:opacity-85"
                                        >
                                            <CheckCircle2
                                                className="h-3 w-3"
                                                strokeWidth={2}
                                                aria-hidden="true"
                                            />
                                            <span>Published</span>
                                        </Link>
                                    ) : (
                                        <span className="inline-flex items-center gap-1 rounded-sm border border-published/25 bg-published-soft px-2 py-0.5 text-[11px] font-medium text-published">
                                            <CheckCircle2
                                                className="h-3 w-3"
                                                strokeWidth={2}
                                                aria-hidden="true"
                                            />
                                            <span>Published</span>
                                        </span>
                                    )
                                ) : loc.editUrl && !loc.isCurrent ? (
                                    <Link
                                        href={loc.editUrl}
                                        className="inline-flex items-center gap-1 rounded-sm border border-border bg-surface px-2 py-0.5 text-[11px] font-medium text-published transition-colors hover:bg-subtle"
                                    >
                                        <Languages
                                            className="h-3 w-3"
                                            strokeWidth={1.75}
                                            aria-hidden="true"
                                        />
                                        <span>Translated</span>
                                    </Link>
                                ) : (
                                    <span className="inline-flex items-center gap-1 rounded-sm border border-border bg-surface px-2 py-0.5 text-[11px] font-medium text-published">
                                        <Languages
                                            className="h-3 w-3"
                                            strokeWidth={1.75}
                                            aria-hidden="true"
                                        />
                                        <span>Translated</span>
                                    </span>
                                )}
                            </div>
                        </div>
                    );
                })}
            </div>

            {/* Outdated vs. Origin Inset Warning Box (`frame:1wo4w6opw7`) */}
            {hasOutdated && (
                <div
                    data-testid="localization-outdated-notice"
                    className="space-y-2.5 rounded-md border border-warning-border bg-warning-soft p-3"
                >
                    <span className="inline-flex items-center gap-1.5 rounded-sm border border-warning-border bg-surface/85 px-2 py-0.5 text-[11.5px] font-medium text-draft">
                        <AlertTriangle className="h-3 w-3 shrink-0" strokeWidth={1.75} aria-hidden="true" />
                        <span>
                            Outdated vs. Origin · {outdatedFields.length}{' '}
                            {outdatedFields.length === 1 ? 'field' : 'fields'}
                        </span>
                    </span>

                    <p className="text-xs leading-relaxed text-ink-secondary">
                        Origin {originCode} updated {originRelative} — review your translation
                    </p>

                    {onOpenReviewChanges && (
                        <button
                            type="button"
                            data-testid="review-translation-changes-btn"
                            onClick={onOpenReviewChanges}
                            className="inline-flex items-center gap-1.5 text-xs font-semibold text-ink transition-opacity hover:opacity-80 cursor-pointer"
                        >
                            <Diff className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                            <span>Review changes</span>
                        </button>
                    )}
                </div>
            )}

            {/* AI Draft Missing Locales Trigger (`frame:gwlp7turlq`, `frame:y09kmyp1b6`) or Zero-Key MCP Prompt */}
            {aiTranslateEnabled &&
                canLocalize &&
                missingCount > 0 &&
                onDraftMissingLocales && (
                    <div className="space-y-1.5 border-t border-border pt-2.5">
                        <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            disabled={draftingMissingLocales || Boolean(localizingSite)}
                            data-testid="ai-draft-missing-locales-btn"
                            onClick={() => void onDraftMissingLocales()}
                            className="h-8 w-full justify-center gap-1.5 text-[12.5px] font-medium"
                        >
                            {draftingMissingLocales ? (
                                <Loader2 className="h-3.5 w-3.5 animate-spin text-ai" aria-hidden="true" />
                            ) : (
                                <AiIcon className="h-3.5 w-3.5 text-ai" strokeWidth={1.75} aria-hidden="true" />
                            )}
                            <span>
                                {draftingMissingLocales
                                    ? 'Drafting locales…'
                                    : `Draft missing locales (${missingCount})`}
                            </span>
                        </Button>
                        <p className="text-center text-[11px] text-ink-muted">
                            {draftOnlyPolicy
                                ? 'Creates in-review drafts in AI / MCP Inbox'
                                : 'Creates draft localizations in AI / MCP Inbox'}
                        </p>
                    </div>
                )}
            {!aiTranslateEnabled &&
                canLocalize &&
                missingCount > 0 &&
                onCopyTranslateMcpPrompt && (
                    <div className="border-t border-border pt-2.5">
                        <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            disabled={Boolean(localizingSite)}
                            data-testid="copy-mcp-translate-prompt-btn"
                            onClick={() => void onCopyTranslateMcpPrompt()}
                            className="h-8 w-full justify-center gap-1.5 text-[12px] font-medium"
                        >
                            <AiIcon className="h-3.5 w-3.5 text-ai" strokeWidth={1.75} aria-hidden="true" />
                            <span>Copy MCP translation prompt</span>
                            <Copy className="h-3 w-3 text-ink-muted" strokeWidth={1.75} aria-hidden="true" />
                        </Button>
                    </div>
                )}
        </div>
    );
}

// ============================================================================
// Translation Changes Review Drawer (`frame:026ak1gury`)
// ============================================================================

function fieldValueToEditableText(value: unknown): string {
    if (value === null || value === undefined) return '';
    if (typeof value === 'string') return value;
    if (typeof value === 'number' || typeof value === 'boolean') return String(value);
    if (Array.isArray(value)) {
        // Extract plain text for Aesop ProseMirror node arrays cleanly.
        const lines: string[] = [];
        for (const item of value) {
            if (item && typeof item === 'object' && (item as Record<string, unknown>).kind === 'prose') {
                const node = (item as { node?: Record<string, unknown> }).node;
                const text = extractProseText(node);
                if (text) lines.push(text);
            } else if (typeof item === 'string') {
                lines.push(item);
            }
        }
        if (lines.length > 0) return lines.join('\n\n');
    }
    return JSON.stringify(value, null, 2);
}

function extractProseText(node: unknown): string {
    if (!node || typeof node !== 'object') return '';
    const rec = node as Record<string, unknown>;
    if (rec.type === 'text' && typeof rec.text === 'string') {
        return rec.text;
    }
    const content = Array.isArray(rec.content) ? rec.content : [];
    return content.map(extractProseText).join('');
}

export interface TranslationReviewSavePayload {
    /** Map of field handle -> updated translation string for fields the translator edited. */
    editedFields: Record<string, string>;
    /** List of field handles explicitly checked as "Mark as up to date". */
    acknowledgedFields: string[];
}

export interface TranslationChangesDrawerProps {
    open: boolean;
    onOpenChange: (open: boolean) => void;
    localization: EntryLocalizationMeta | null | undefined;
    currentSiteCode: string;
    currentData: Record<string, unknown>;
    currentBodyMarkdown: string;
    saving?: boolean;
    /** Called when clicking "Save translation" (`frame:026ak1gury`). */
    onSaveTranslation: (payload: TranslationReviewSavePayload) => void | Promise<void>;
}

/**
 * 680px Right-Edge Translation Changes Review Drawer (`frame:026ak1gury`):
 * - Displays what changed on the origin (`InlineOriginDiff`: removed & added words marked by color +
 *   strikethrough/underline) directly above the translator's editable field — NEVER overwriting it.
 * - Each outdated field has a `"Mark as up to date"` checkbox; unchecked fields stay `Outdated`.
 */
export function TranslationChangesDrawer({
    open,
    onOpenChange,
    localization,
    currentSiteCode,
    currentData,
    currentBodyMarkdown,
    saving = false,
    onSaveTranslation,
}: TranslationChangesDrawerProps) {
    const outdatedFields: readonly OutdatedFieldDiff[] = React.useMemo(
        () => localization?.outdatedFields ?? [],
        [localization?.outdatedFields],
    );
    const [draftTexts, setDraftTexts] = React.useState<Record<string, string>>({});
    const [checkedMap, setCheckedMap] = React.useState<Record<string, boolean>>({});

    // Re-seed editable copies whenever the drawer opens.
    React.useEffect(() => {
        if (!open) return;
        const initial: Record<string, string> = {};
        for (const field of outdatedFields) {
            const raw =
                field.handle === 'body_markdown'
                    ? currentBodyMarkdown
                    : currentData[field.handle];
            initial[field.handle] = fieldValueToEditableText(raw);
        }
        setDraftTexts(initial);
        setCheckedMap({});
    }, [currentBodyMarkdown, currentData, open, outdatedFields]);

    if (!localization?.isLocalized) {
        return null;
    }

    const originCode = localization.originCode ?? 'EN';
    const originLanguage =
        originCode === 'EN'
            ? 'English'
            : localization.originName ?? originCode;
    const originRelative = localization.originUpdatedRelative ?? 'recently';
    const originAuthor = localization.originUpdatedBy ?? 'an editor';

    const checkedCount = outdatedFields.filter((f) => Boolean(checkedMap[f.handle])).length;
    const totalCount = outdatedFields.length;

    const handleSubmit = async () => {
        if (saving) return;
        const editedFields: Record<string, string> = {};
        for (const field of outdatedFields) {
            const originalText = fieldValueToEditableText(
                field.handle === 'body_markdown'
                    ? currentBodyMarkdown
                    : currentData[field.handle],
            );
            const nextText = draftTexts[field.handle] ?? originalText;
            if (nextText !== originalText) {
                editedFields[field.handle] = nextText;
            }
        }
        const acknowledgedFields = outdatedFields
            .filter((f) => Boolean(checkedMap[f.handle]))
            .map((f) => f.handle);

        await onSaveTranslation({ editedFields, acknowledgedFields });
    };

    return (
        <Sheet open={open} onOpenChange={onOpenChange}>
            <SheetContent
                side="right"
                hideCloseButton
                data-testid="translation-changes-drawer"
                className="w-full max-w-[680px] rounded-l-lg p-0"
            >
                <SheetTitle className="sr-only">Review translation changes</SheetTitle>
                <SheetDescription className="sr-only">
                    Review origin field changes alongside your translation and mark each field up
                    to date when ready.
                </SheetDescription>

                {/* 56px Header (`frame:026ak1gury`) */}
                <div className="flex h-14 shrink-0 items-center justify-between gap-3 border-b border-border bg-surface px-4">
                    <div className="flex min-w-0 items-center gap-2">
                        <Diff
                            className="h-4 w-4 shrink-0 text-ink-secondary"
                            strokeWidth={1.75}
                            aria-hidden="true"
                        />
                        <h2 className="shrink-0 text-[15px] font-semibold text-ink">
                            Review changes
                        </h2>
                        <span className="truncate text-xs text-ink-muted">
                            {originCode} origin updated {originRelative} by {originAuthor}
                        </span>
                    </div>

                    <div className="flex shrink-0 items-center gap-1.5">
                        <button
                            type="button"
                            aria-label="Close review changes"
                            onClick={() => onOpenChange(false)}
                            className="inline-flex h-8 w-8 items-center justify-center rounded-md text-ink-secondary transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                        >
                            <X className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                        </button>
                        <Kbd>Esc</Kbd>
                    </div>
                </div>

                {/* Progress & Legend Bar (`frame:026ak1gury`) */}
                <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-border bg-surface px-4 py-2.5 text-xs">
                    <div className="flex items-center gap-2.5">
                        <div className="flex items-center gap-1" aria-hidden="true">
                            {outdatedFields.map((field) => (
                                <span
                                    key={field.handle}
                                    className={cn(
                                        'h-1 w-6 rounded-full transition-colors',
                                        checkedMap[field.handle]
                                            ? 'bg-published'
                                            : 'bg-border-strong',
                                    )}
                                />
                            ))}
                        </div>
                        <span
                            data-testid="translation-progress-count"
                            className="font-medium text-ink tabular-nums"
                        >
                            {checkedCount} of {totalCount} up to date
                        </span>
                    </div>

                    <div className="flex items-center gap-1.5">
                        <span className="rounded-sm bg-danger-soft px-1.5 py-0.5 text-[11px] font-medium text-danger line-through decoration-danger/70">
                            Removed in {originLanguage}
                        </span>
                        <span className="rounded-sm bg-published-soft px-1.5 py-0.5 text-[11px] font-medium text-published underline decoration-published/70 underline-offset-2">
                            Added in {originLanguage}
                        </span>
                    </div>
                </div>

                {/* Scrollable Outdated Field Review Cards */}
                <div className="flex-1 space-y-4 overflow-y-auto bg-canvas p-4">
                    {outdatedFields.length === 0 ? (
                        <div className="rounded-md border border-border bg-surface p-6 text-center text-sm text-ink-muted">
                            All translated fields are up to date with {originCode}.
                        </div>
                    ) : (
                        outdatedFields.map((field) => {
                            const isChecked = Boolean(checkedMap[field.handle]);
                            const originalText = fieldValueToEditableText(
                                field.handle === 'body_markdown'
                                    ? currentBodyMarkdown
                                    : currentData[field.handle],
                            );
                            const currentDraft = draftTexts[field.handle] ?? originalText;
                            const isEdited = currentDraft !== originalText;
                            const checkboxId = `translation-ack-${field.handle}`;

                            return (
                                <article
                                    key={field.handle}
                                    data-testid={`translation-review-card-${field.handle}`}
                                    className="overflow-hidden rounded-md border border-border bg-surface shadow-sm"
                                >
                                    {/* Card Header */}
                                    <div className="flex items-center justify-between gap-2 border-b border-border bg-subtle/40 px-4 py-2.5">
                                        <div className="flex items-center gap-2">
                                            <FieldTypeIcon type={field.fieldType} />
                                            <span className="font-mono text-xs font-semibold text-ink">
                                                {field.handle}
                                            </span>
                                            <span className="text-xs text-ink-muted">
                                                {formatFieldTypeLabel(field.fieldType)}
                                            </span>
                                        </div>

                                        {isChecked ? (
                                            <span className="inline-flex items-center gap-1 rounded-sm border border-published/25 bg-published-soft px-2 py-0.5 text-[11px] font-medium text-published">
                                                <CheckCircle2
                                                    className="h-3 w-3"
                                                    strokeWidth={2}
                                                    aria-hidden="true"
                                                />
                                                <span>Up to date</span>
                                            </span>
                                        ) : (
                                            <span className="inline-flex items-center gap-1 rounded-sm border border-warning-border bg-warning-soft px-2 py-0.5 text-[11px] font-medium text-draft">
                                                <AlertTriangle
                                                    className="h-3 w-3"
                                                    strokeWidth={1.75}
                                                    aria-hidden="true"
                                                />
                                                <span>Outdated</span>
                                            </span>
                                        )}
                                    </div>

                                    {/* Card Body: Origin Diff + Editable Translation */}
                                    <div className="space-y-4 p-4">
                                        <div className="space-y-1.5">
                                            <div className="flex items-center gap-1.5 text-xs text-ink-muted">
                                                <span className="font-mono text-[11px] font-semibold text-ink-secondary">
                                                    {originCode}
                                                </span>
                                                <span>What changed in {originLanguage}</span>
                                            </div>
                                            <div className="rounded-md border border-border bg-subtle/40 p-3">
                                                <InlineOriginDiff
                                                    previousValue={field.originPrevious}
                                                    currentValue={field.originCurrent}
                                                />
                                            </div>
                                        </div>

                                        <div className="space-y-1.5">
                                            <div className="flex items-center justify-between gap-2 text-xs">
                                                <span className="flex items-center gap-1.5 text-ink-muted">
                                                    <span className="font-mono text-[11px] font-semibold text-ink">
                                                        {currentSiteCode}
                                                    </span>
                                                    <span>Your translation</span>
                                                </span>
                                                {isEdited && (
                                                    <span className="font-medium text-ink-muted">
                                                        Edited
                                                    </span>
                                                )}
                                            </div>
                                            <Textarea
                                                aria-label={`${field.label} translation`}
                                                data-testid={`translation-input-${field.handle}`}
                                                rows={field.fieldType === 'text' ? 2 : 3}
                                                value={currentDraft}
                                                onChange={(e) =>
                                                    setDraftTexts((prev) => ({
                                                        ...prev,
                                                        [field.handle]: e.target.value,
                                                    }))
                                                }
                                                className="bg-surface text-[13.5px] leading-relaxed"
                                            />
                                        </div>
                                    </div>

                                    {/* Per-Field Acknowledge Checkbox Footer */}
                                    <div className="flex items-center justify-between gap-2 border-t border-border bg-subtle/30 px-4 py-2.5">
                                        <label
                                            htmlFor={checkboxId}
                                            className="inline-flex items-center gap-2 text-xs font-medium text-ink cursor-pointer"
                                        >
                                            <Checkbox
                                                id={checkboxId}
                                                data-testid={`translation-ack-checkbox-${field.handle}`}
                                                checked={isChecked}
                                                onCheckedChange={(checked) =>
                                                    setCheckedMap((prev) => ({
                                                        ...prev,
                                                        [field.handle]: checked === true,
                                                    }))
                                                }
                                            />
                                            <span>
                                                {isChecked
                                                    ? 'Marked as up to date'
                                                    : 'Mark as up to date'}
                                            </span>
                                        </label>
                                    </div>
                                </article>
                            );
                        })
                    )}
                </div>

                {/* Footer (`frame:026ak1gury`) */}
                <div className="flex shrink-0 items-center justify-between gap-3 border-t border-border bg-surface px-4 py-3.5">
                    <span className="text-xs text-ink-muted">
                        Fields you don&apos;t mark stay Outdated.
                    </span>
                    <div className="flex items-center gap-2">
                        <button
                            type="button"
                            disabled={saving}
                            onClick={() => onOpenChange(false)}
                            className="px-2.5 py-1.5 text-[13px] font-medium text-ink-secondary transition-colors hover:text-ink cursor-pointer"
                        >
                            Cancel
                        </button>
                        <Button
                            type="button"
                            size="sm"
                            disabled={saving}
                            data-testid="save-translation-btn"
                            onClick={() => void handleSubmit()}
                        >
                            {saving ? 'Saving…' : 'Save translation'}
                        </Button>
                    </div>
                </div>
            </SheetContent>
        </Sheet>
    );
}
