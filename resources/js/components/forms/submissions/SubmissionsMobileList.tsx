import { Paperclip } from 'lucide-react';
import { cn } from '@/lib/utils';
import type { SubmissionColumnDto, SubmissionRowDto } from '@/types/forms';

export interface SubmissionsMobileListProps {
    columns: SubmissionColumnDto[];
    items: SubmissionRowDto[];
    isSpamTab: boolean;
    onOpenDetail: (id: string) => void;
}

export function SubmissionsMobileList({
    columns,
    items,
    isSpamTab,
    onOpenDetail,
}: SubmissionsMobileListProps) {
    const primaryCol = columns[0];
    const secondCol = columns[1];
    const chipCol = columns.find((c) => c.displayKind === 'chip') ?? columns[2];
    const msgCol = columns.find((c) => c.displayKind === 'truncate') ?? columns[3];

    return (
        <div className="mt-3.5 space-y-2.5 md:hidden">
            {items.length === 0 ? (
                <div className="rounded-xl border border-border bg-surface p-8 text-center text-[13px] text-ink-muted">
                    {isSpamTab ? 'No quarantined spam.' : 'No submissions yet.'}
                </div>
            ) : (
                items.map((row) => {
                    const primaryVal = primaryCol ? row.cells[primaryCol.handle] : row.submissionId;
                    const emailVal = secondCol ? row.cells[secondCol.handle] : '';
                    const chipVal = chipCol ? row.cells[chipCol.handle] : '';
                    const msgVal = msgCol ? row.cells[msgCol.handle] : '';
                    return (
                        <button
                            key={row.submissionId}
                            type="button"
                            onClick={() => onOpenDetail(row.submissionId)}
                            className="block w-full rounded-xl border border-border bg-surface p-3 text-left transition-colors active:bg-subtle"
                        >
                            <div className="flex items-start justify-between gap-2">
                                <div className="flex min-w-0 items-center gap-1.5">
                                    <span
                                        className={cn(
                                            'truncate text-[14px]',
                                            row.isUnread && !isSpamTab
                                                ? 'font-semibold text-ink'
                                                : 'font-medium text-ink-secondary',
                                        )}
                                    >
                                        {primaryVal || row.submissionId}
                                    </span>
                                    {row.isUnread && !isSpamTab && (
                                        <span
                                            className="h-1.5 w-1.5 shrink-0 rounded-full bg-signal"
                                            aria-label="Unread"
                                        />
                                    )}
                                </div>
                                <span className="shrink-0 font-mono text-[11.5px] text-ink-muted">
                                    {row.createdTable}
                                </span>
                            </div>
                            {emailVal && (
                                <div className="mt-0.5 truncate font-mono text-[12px] text-ink-muted">
                                    {emailVal}
                                </div>
                            )}
                            {msgVal && (
                                <p className="mt-1.5 line-clamp-2 text-[13px] leading-snug text-ink-secondary">
                                    {msgVal}
                                </p>
                            )}
                            <div className="mt-2 flex flex-wrap items-center gap-2">
                                {chipVal && (
                                    <span className="rounded bg-subtle px-2 py-0.5 text-[11.5px] font-medium text-ink-secondary">
                                        {chipVal}
                                    </span>
                                )}
                                {row.fileCount > 0 && (
                                    <span className="inline-flex items-center gap-1 font-mono text-[11.5px] text-ink-muted">
                                        <Paperclip className="h-3 w-3" />
                                        {row.fileCount}
                                    </span>
                                )}
                            </div>
                        </button>
                    );
                })
            )}
        </div>
    );
}
