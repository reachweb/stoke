/**
 * Collapsible Entry Meta Inspector Editorial Readiness & Auto-Taxonomy Card (`R8.1` Wave 6).
 *
 * Strictly implements Paraframe `frame:y09kmyp1b6`:
 * - Compact 1px-bordered, 8px-radius card with quiet density (no charts, bars, or KPI tiles).
 * - Three tabular-mono rows: Clarity, SEO readiness, and Placeholders.
 * - Confidence-badged one-click "Suggested tags" pills showing ONLY terms not yet assigned to the
 *   entry (neutral border/surface — never coral, since pills are unselected suggestions).
 * - AI Violet (`text-ai`) reserved exclusively for the AiIcon marker icon.
 */

import * as React from 'react';
import {
    AlertTriangle,
    CheckCircle2,
    ChevronDown,
    ChevronUp,
    Loader2,
    Plus,
    RefreshCw,
} from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import { cn } from '@/lib/utils';
import type {
    EditorialReadinessDto,
    ScoreAnswerDto,
    SuggestedTaxonomyTermDto,
    TaxonomyTermSuggestionsDto,
} from '@/types/ai';

export interface EditorialReadinessCardProps {
    readiness: EditorialReadinessDto | null;
    taxonomies: readonly TaxonomyTermSuggestionsDto[];
    /** Lowercase taxonomy-scoped keys (`${taxonomy}:${slug}` / `${taxonomy}:${termId}`) or term IDs already assigned to the entry. */
    assignedTermValues: ReadonlySet<string>;
    loading?: boolean;
    disabled?: boolean;
    /** Allows read-only viewers (`entries.view`) to run readiness checks even when `canEditTerms` is false. */
    canCheck?: boolean;
    /** Controls whether one-click suggested tag pills can mutate the entry form (`entries.edit`). */
    canEditTerms?: boolean;
    errorMessage?: string | null;
    onCheck: () => void | Promise<void>;
    onAddSuggestedTerm: (taxonomy: string, term: SuggestedTaxonomyTermDto) => void;
    className?: string;
}

function formatScoreRow(answer: ScoreAnswerDto | null | undefined): {
    percent: number;
    label: string;
    tone: 'published' | 'draft' | 'danger';
} {
    const probabilities = Array.isArray(answer?.probabilities) ? answer.probabilities : [];
    const legend = Array.isArray(answer?.legend) ? answer.legend : [];
    const rawScore = typeof answer?.score === 'number' && Number.isFinite(answer.score) ? answer.score : 0;
    const levelCount = Math.max(probabilities.length, legend.length);
    const normalized =
        levelCount >= 2
            ? Math.min(1, Math.max(0, rawScore / (levelCount - 1)))
            : Math.min(1, Math.max(0, rawScore));
    const percent = Math.round(normalized * 100);

    let topIdx = 0;
    if (probabilities.length > 0) {
        let maxProb = -1;
        probabilities.forEach((p, idx) => {
            if (Number.isFinite(p) && p > maxProb) {
                maxProb = p;
                topIdx = idx;
            }
        });
    } else if (levelCount > 0) {
        topIdx = Math.min(levelCount - 1, Math.max(0, Math.round(rawScore)));
    }
    const label = legend[topIdx] ?? (percent >= 80 ? 'Strong' : percent >= 60 ? 'Good' : 'Needs work');
    const tone: 'published' | 'draft' | 'danger' =
        percent >= 80 ? 'published' : percent >= 55 ? 'draft' : 'danger';

    return { percent, label, tone };
}

export function EditorialReadinessCard({
    readiness,
    taxonomies,
    assignedTermValues,
    loading = false,
    disabled = false,
    canCheck,
    canEditTerms,
    errorMessage = null,
    onCheck,
    onAddSuggestedTerm,
    className,
}: EditorialReadinessCardProps) {
    const [expanded, setExpanded] = React.useState(true);
    const panelId = React.useId();
    const checkDisabled = canCheck !== undefined ? !canCheck || loading : disabled || loading;
    const termEditDisabled = canEditTerms !== undefined ? !canEditTerms : disabled;

    // Flatten and filter out any tag/term already present on the entry (`frame:y09kmyp1b6`).
    const suggestedItems = React.useMemo(() => {
        const out: Array<{
            taxonomy: string;
            taxonomyTitle: string;
            term: SuggestedTaxonomyTermDto;
        }> = [];
        const seen = new Set<string>();
        for (const group of taxonomies) {
            const taxKey = group.taxonomy.toLowerCase();
            for (const term of group.suggestions) {
                const slugKey = term.slug.toLowerCase();
                const idKey = term.termId.toLowerCase();
                const scopedSlugKey = `${taxKey}:${slugKey}`;
                const scopedIdKey = `${taxKey}:${idKey}`;
                if (
                    assignedTermValues.has(scopedSlugKey) ||
                    assignedTermValues.has(scopedIdKey) ||
                    assignedTermValues.has(idKey) ||
                    seen.has(scopedSlugKey)
                ) {
                    continue;
                }
                seen.add(scopedSlugKey);
                out.push({
                    taxonomy: group.taxonomy,
                    taxonomyTitle: group.taxonomyTitle || group.taxonomy,
                    term,
                });
            }
        }
        return out;
    }, [assignedTermValues, taxonomies]);

    const clarityRow = readiness ? formatScoreRow(readiness.clarity) : null;
    const seoRow = readiness ? formatScoreRow(readiness.seo_readiness) : null;

    return (
        <section
            data-testid="editorial-readiness-card"
            aria-label="Editorial readiness"
            className={cn(
                'rounded-md border border-border bg-surface text-ink',
                className,
            )}
        >
            {/* Card Header (`frame:y09kmyp1b6`) — single expand/collapse button with aria-controls */}
            <div className="flex items-center justify-between gap-2 px-3 py-2.5">
                <button
                    type="button"
                    onClick={() => setExpanded((prev) => !prev)}
                    aria-expanded={expanded}
                    aria-controls={panelId}
                    className="flex min-w-0 flex-1 items-center gap-1.5 text-left text-[13px] font-semibold text-ink cursor-pointer"
                >
                    <AiIcon
                        className="h-3.5 w-3.5 shrink-0 text-ai"
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                    <span className="truncate">Editorial readiness</span>
                    {expanded ? (
                        <ChevronUp
                            className="ml-auto h-3.5 w-3.5 shrink-0 text-ink-muted"
                            strokeWidth={1.75}
                            aria-hidden="true"
                        />
                    ) : (
                        <ChevronDown
                            className="ml-auto h-3.5 w-3.5 shrink-0 text-ink-muted"
                            strokeWidth={1.75}
                            aria-hidden="true"
                        />
                    )}
                </button>

                <button
                    type="button"
                    disabled={checkDisabled}
                    data-testid="editorial-readiness-check-btn"
                    onClick={() => void onCheck()}
                    className="inline-flex h-6 shrink-0 items-center gap-1 rounded-sm px-1.5 text-[11.5px] font-medium text-ink-secondary transition-colors hover:bg-subtle hover:text-ink disabled:cursor-not-allowed disabled:opacity-50 cursor-pointer"
                >
                    {loading ? (
                        <Loader2 className="h-3 w-3 animate-spin text-ai" aria-hidden="true" />
                    ) : (
                        <RefreshCw className="h-3 w-3" strokeWidth={1.75} aria-hidden="true" />
                    )}
                    <span>{readiness ? 'Re-check' : 'Check'}</span>
                </button>
            </div>

            {expanded && (
                <div
                    id={panelId}
                    className="space-y-3 border-t border-border px-3 py-2.5 text-[12.5px]"
                >
                    {errorMessage && (
                        <p role="alert" className="text-xs text-danger">
                            {errorMessage}
                        </p>
                    )}

                    {!readiness && !loading && suggestedItems.length === 0 && (
                        <div className="space-y-2">
                            <p className="text-xs leading-relaxed text-ink-muted">
                                Run a pre-publish check for clarity, SEO readiness, placeholders, and
                                taxonomy tag suggestions.
                            </p>
                            <button
                                type="button"
                                disabled={checkDisabled}
                                onClick={() => void onCheck()}
                                className="inline-flex h-7 w-full items-center justify-center gap-1.5 rounded-sm border border-border bg-surface px-2.5 text-xs font-medium text-ink transition-colors hover:bg-subtle disabled:cursor-not-allowed disabled:opacity-50 cursor-pointer"
                            >
                                <AiIcon className="h-3 w-3 text-ai" strokeWidth={1.75} aria-hidden="true" />
                                <span>Check readiness &amp; tags</span>
                            </button>
                        </div>
                    )}

                    {loading && !readiness && (
                        <div className="flex items-center gap-2 py-2 text-xs text-ink-muted">
                            <Loader2 className="h-3.5 w-3.5 animate-spin text-ai" aria-hidden="true" />
                            <span>Checking editorial readiness…</span>
                        </div>
                    )}

                    {readiness && clarityRow && seoRow && (
                        <dl className="space-y-1.5">
                            <div className="flex items-center justify-between gap-2">
                                <dt className="text-ink-secondary">Clarity</dt>
                                <dd className="flex items-center gap-1.5 font-mono text-[12px] tabular-nums text-ink">
                                    <span
                                        className={cn(
                                            'h-1.5 w-1.5 shrink-0 rounded-full',
                                            clarityRow.tone === 'published'
                                                ? 'bg-published'
                                                : clarityRow.tone === 'draft'
                                                  ? 'bg-draft'
                                                  : 'bg-danger',
                                        )}
                                        aria-hidden="true"
                                    />
                                    <span className="font-semibold">{clarityRow.percent}%</span>
                                    <span className="text-ink-disabled">·</span>
                                    <span className="font-sans text-ink-secondary">
                                        {clarityRow.label}
                                    </span>
                                </dd>
                            </div>

                            <div className="flex items-center justify-between gap-2">
                                <dt className="text-ink-secondary">SEO readiness</dt>
                                <dd className="flex items-center gap-1.5 font-mono text-[12px] tabular-nums text-ink">
                                    <span
                                        className={cn(
                                            'h-1.5 w-1.5 shrink-0 rounded-full',
                                            seoRow.tone === 'published'
                                                ? 'bg-published'
                                                : seoRow.tone === 'draft'
                                                  ? 'bg-draft'
                                                  : 'bg-danger',
                                        )}
                                        aria-hidden="true"
                                    />
                                    <span className="font-semibold">{seoRow.percent}%</span>
                                    <span className="text-ink-disabled">·</span>
                                    <span className="font-sans text-ink-secondary">
                                        {seoRow.label}
                                    </span>
                                </dd>
                            </div>

                            <div className="flex items-center justify-between gap-2">
                                <dt className="text-ink-secondary">Placeholders</dt>
                                <dd className="flex items-center gap-1.5 text-[12px]">
                                    {readiness.has_placeholders ? (
                                        <>
                                            <AlertTriangle
                                                className="h-3.5 w-3.5 shrink-0 text-draft"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                            <span className="font-medium text-draft">
                                                Detected
                                            </span>
                                        </>
                                    ) : (
                                        <>
                                            <CheckCircle2
                                                className="h-3.5 w-3.5 shrink-0 text-published"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                            <span className="text-ink-secondary">
                                                None detected
                                            </span>
                                        </>
                                    )}
                                </dd>
                            </div>
                        </dl>
                    )}

                    {/* Suggested Tags (`frame:y09kmyp1b6`) — shown whenever suggestions exist */}
                    {suggestedItems.length > 0 && (
                        <div className={cn('space-y-2', readiness && 'border-t border-border pt-2.5')}>
                            <div className="text-[11.5px] font-medium text-ink-muted">
                                Suggested tags
                            </div>
                            <div
                                data-testid="suggested-tags-list"
                                className="flex flex-wrap gap-1.5"
                            >
                                {suggestedItems.map(({ taxonomy, taxonomyTitle, term }) => {
                                    const pct = Math.round(
                                        (Number.isFinite(term.probability) ? term.probability : 0) *
                                            100,
                                    );
                                    const termLabel = term.title || term.slug;
                                    return (
                                        <button
                                            key={`${taxonomy}:${term.slug}`}
                                            type="button"
                                            disabled={termEditDisabled}
                                            aria-label={`Add ${termLabel} to ${taxonomyTitle} (${pct}% confidence)`}
                                            data-testid={`suggested-tag-${term.slug}`}
                                            onClick={() => onAddSuggestedTerm(taxonomy, term)}
                                            className="inline-flex h-6 items-center gap-1 rounded-sm border border-border bg-surface px-2 text-[11.5px] text-ink transition-colors hover:border-border-strong hover:bg-subtle disabled:cursor-not-allowed disabled:opacity-50 cursor-pointer"
                                        >
                                            <span className="font-medium">{term.slug}</span>
                                            <span className="text-ink-disabled" aria-hidden="true">
                                                ·
                                            </span>
                                            <span className="font-mono text-[11px] text-ink-muted tabular-nums">
                                                {pct}%
                                            </span>
                                            <Plus
                                                className="h-3 w-3 text-ink-muted"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                        </button>
                                    );
                                })}
                            </div>
                        </div>
                    )}
                </div>
            )}
        </section>
    );
}
