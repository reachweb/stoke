import { Check, Paperclip, Trash2 } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { cn } from '@/lib/utils';
import type {
    FormWorkspaceHeaderDto,
    SubmissionColumnDto,
    SubmissionRowDto,
    SubmissionsInboxPayloadDto,
} from '@/types/forms';

export interface SubmissionsTableProps {
    workspace: FormWorkspaceHeaderDto;
    columns: SubmissionColumnDto[];
    inbox?: SubmissionsInboxPayloadDto;
    items: SubmissionRowDto[];
    isSpamTab: boolean;
    selectedIds: Set<string>;
    allSelected: boolean;
    someSelected: boolean;
    onToggleAll: () => void;
    onToggleRow: (id: string) => void;
    onOpenDetail: (id: string) => void;
    onRescueRow: (id: string) => void;
    onDeleteRow: (id: string) => void;
    onPageChange: (page: number) => void;
}

export function SubmissionsTable({
    workspace,
    columns,
    inbox,
    items,
    isSpamTab,
    selectedIds,
    allSelected,
    someSelected,
    onToggleAll,
    onToggleRow,
    onOpenDetail,
    onRescueRow,
    onDeleteRow,
    onPageChange,
}: SubmissionsTableProps) {
    return (
        <div className="mt-3.5 hidden overflow-hidden rounded-xl border border-border bg-surface md:block">
            <div className="overflow-x-auto">
                <table className="w-full border-collapse text-left text-[13px]">
                    <thead>
                        <tr className="border-b border-border bg-subtle/60 text-[11px] font-medium uppercase tracking-[0.5px] text-ink-muted">
                            <th className="w-10 py-2.5 pl-3.5 pr-1">
                                <button
                                    type="button"
                                    role="checkbox"
                                    aria-checked={
                                        allSelected ? true : someSelected ? 'mixed' : false
                                    }
                                    aria-label="Select all submissions"
                                    onClick={onToggleAll}
                                    className={cn(
                                        'grid h-4 w-4 place-items-center rounded-[4px] border transition-colors',
                                        allSelected || someSelected
                                            ? 'border-signal bg-signal text-ink'
                                            : 'border-border-strong bg-surface',
                                    )}
                                >
                                    {allSelected ? (
                                        <Check className="h-3 w-3 stroke-[2.5]" />
                                    ) : someSelected ? (
                                        <span className="h-0.5 w-2 bg-current" />
                                    ) : null}
                                </button>
                            </th>
                            {!isSpamTab && <th className="w-4 px-0 py-2.5" />}
                            {columns.map((col) => (
                                <th key={col.handle} className="px-3 py-2.5 font-medium">
                                    {col.label}
                                </th>
                            ))}
                            {isSpamTab ? (
                                <th className="px-3 py-2.5 font-medium">Reason</th>
                            ) : (
                                <th className="px-3 py-2.5 font-medium">Files</th>
                            )}
                            <th className="px-3 py-2.5 text-right font-medium">Submitted ↓</th>
                            {isSpamTab && <th className="py-2.5 pr-3.5 pl-2" />}
                        </tr>
                    </thead>
                    <tbody className="divide-y divide-border">
                        {!inbox ? (
                            <tr>
                                <td
                                    colSpan={columns.length + 4}
                                    className="px-4 py-10 text-center text-[13px] text-ink-muted"
                                >
                                    Loading submissions…
                                </td>
                            </tr>
                        ) : items.length === 0 ? (
                            <tr>
                                <td
                                    colSpan={columns.length + 4}
                                    className="px-4 py-12 text-center text-[13px] text-ink-muted"
                                >
                                    {isSpamTab
                                        ? 'No quarantined spam submissions.'
                                        : 'No submissions yet.'}
                                </td>
                            </tr>
                        ) : (
                            items.map((row) => {
                                const selected = selectedIds.has(row.submissionId);
                                return (
                                    <tr
                                        key={row.submissionId}
                                        onClick={() => onOpenDetail(row.submissionId)}
                                        className={cn(
                                            'relative h-9 cursor-pointer transition-colors',
                                            selected
                                                ? 'bg-accent-soft/70'
                                                : 'hover:bg-interactive-hover/60',
                                        )}
                                    >
                                        <td
                                            className={cn(
                                                'relative py-2 pl-3.5 pr-1',
                                                selected &&
                                                    'before:absolute before:inset-y-0 before:left-0 before:w-[3px] before:bg-signal',
                                            )}
                                            onClick={(e) => e.stopPropagation()}
                                        >
                                            <button
                                                type="button"
                                                role="checkbox"
                                                aria-checked={selected}
                                                aria-label={`Select submission ${row.submissionId}`}
                                                onClick={() => onToggleRow(row.submissionId)}
                                                className={cn(
                                                    'grid h-4 w-4 place-items-center rounded-[4px] border transition-colors',
                                                    selected
                                                        ? 'border-signal bg-signal text-ink'
                                                        : 'border-border-strong bg-surface',
                                                )}
                                            >
                                                {selected && (
                                                    <Check className="h-3 w-3 stroke-[2.5]" />
                                                )}
                                            </button>
                                        </td>

                                        {!isSpamTab && (
                                            <td className="px-0 py-2">
                                                {row.isUnread && (
                                                    <span
                                                        className="inline-block h-1.5 w-1.5 rounded-full bg-signal"
                                                        aria-label="Unread"
                                                    />
                                                )}
                                            </td>
                                        )}

                                        {columns.map((col) => {
                                            const val = row.cells[col.handle] ?? '';
                                            if (col.displayKind === 'primary') {
                                                return (
                                                    <td
                                                        key={col.handle}
                                                        className={cn(
                                                            'max-w-[180px] truncate px-3 py-2',
                                                            !isSpamTab && row.isUnread
                                                                ? 'font-medium text-ink'
                                                                : 'text-ink-secondary',
                                                        )}
                                                    >
                                                        {val || '—'}
                                                    </td>
                                                );
                                            }
                                            if (col.displayKind === 'mono') {
                                                return (
                                                    <td
                                                        key={col.handle}
                                                        className="max-w-[200px] truncate px-3 py-2 font-mono text-[12px] text-ink-secondary"
                                                    >
                                                        {val || '—'}
                                                    </td>
                                                );
                                            }
                                            if (col.displayKind === 'chip') {
                                                return (
                                                    <td key={col.handle} className="px-3 py-2">
                                                        {val ? (
                                                            <span className="inline-flex rounded bg-subtle px-2 py-0.5 text-[11.5px] font-medium text-ink-secondary">
                                                                {val}
                                                            </span>
                                                        ) : (
                                                            <span className="text-ink-muted">—</span>
                                                        )}
                                                    </td>
                                                );
                                            }
                                            return (
                                                <td
                                                    key={col.handle}
                                                    className={cn(
                                                        'max-w-[320px] truncate px-3 py-2',
                                                        !isSpamTab && row.isUnread
                                                            ? 'text-ink'
                                                            : 'text-ink-secondary',
                                                    )}
                                                >
                                                    {val || '—'}
                                                </td>
                                            );
                                        })}

                                        {isSpamTab ? (
                                            <td className="px-3 py-2">
                                                {row.spamReasonLabels.length > 0 ? (
                                                    <span className="inline-flex rounded bg-subtle px-2 py-0.5 text-[11.5px] font-medium text-ink-secondary">
                                                        {row.spamReasonLabels[0]}
                                                    </span>
                                                ) : (
                                                    <span className="text-ink-muted">Spam</span>
                                                )}
                                            </td>
                                        ) : (
                                            <td className="px-3 py-2 font-mono text-[12px] text-ink-muted">
                                                {row.fileCount > 0 ? (
                                                    <span className="inline-flex items-center gap-1">
                                                        <Paperclip className="h-3 w-3" />
                                                        {row.fileCount}
                                                    </span>
                                                ) : null}
                                            </td>
                                        )}

                                        <td className="whitespace-nowrap px-3 py-2 text-right font-mono text-[12px] text-ink-muted">
                                            {row.createdTable}
                                        </td>

                                        {isSpamTab && (
                                            <td
                                                className="whitespace-nowrap py-1.5 pr-3.5 pl-2 text-right"
                                                onClick={(e) => e.stopPropagation()}
                                            >
                                                <div className="inline-flex items-center gap-1.5">
                                                    {workspace.canManageSubmissions && (
                                                        <Button
                                                            type="button"
                                                            variant="outline"
                                                            size="sm"
                                                            className="h-7 px-2.5 text-xs"
                                                            onClick={() =>
                                                                onRescueRow(row.submissionId)
                                                            }
                                                        >
                                                            Not spam
                                                        </Button>
                                                    )}
                                                    {workspace.canDeleteSubmissions && (
                                                        <button
                                                            type="button"
                                                            aria-label="Delete spam submission"
                                                            onClick={() =>
                                                                onDeleteRow(row.submissionId)
                                                            }
                                                            className="grid h-7 w-7 place-items-center rounded text-danger hover:bg-danger-soft"
                                                        >
                                                            <Trash2 className="h-3.5 w-3.5" />
                                                        </button>
                                                    )}
                                                </div>
                                            </td>
                                        )}
                                    </tr>
                                );
                            })
                        )}
                    </tbody>
                </table>
            </div>

            {inbox && inbox.total > 0 && (
                <div className="flex items-center justify-between border-t border-border px-4 py-2.5 text-[12px] text-ink-muted">
                    <span>
                        Showing {(inbox.page - 1) * inbox.perPage + 1}–
                        {Math.min(inbox.page * inbox.perPage, inbox.total)} of {inbox.total}
                    </span>
                    <div className="flex items-center gap-2">
                        <span>
                            Page {inbox.page} of {inbox.totalPages}
                        </span>
                        {inbox.page > 1 && (
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                className="h-7 px-2 text-xs"
                                onClick={() => onPageChange(inbox.page - 1)}
                            >
                                Prev
                            </Button>
                        )}
                        {inbox.page < inbox.totalPages && (
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                className="h-7 px-2 text-xs"
                                onClick={() => onPageChange(inbox.page + 1)}
                            >
                                Next
                            </Button>
                        )}
                    </div>
                </div>
            )}
        </div>
    );
}
