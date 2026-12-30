import { Download, MailOpen, ShieldAlert, Trash2, X } from 'lucide-react';

export interface SubmissionsBulkBarProps {
    selectedCount: number;
    canManageSubmissions: boolean;
    canExportSubmissions: boolean;
    canDeleteSubmissions: boolean;
    busy: boolean;
    exportSelectedHref: string;
    onClear: () => void;
    onMarkRead: () => void;
    onMarkSpam: () => void;
    onRequestDelete: () => void;
}

export function SubmissionsBulkBar({
    selectedCount,
    canManageSubmissions,
    canExportSubmissions,
    canDeleteSubmissions,
    busy,
    exportSelectedHref,
    onClear,
    onMarkRead,
    onMarkSpam,
    onRequestDelete,
}: SubmissionsBulkBarProps) {
    if (selectedCount === 0) return null;

    return (
        <div className="fixed bottom-5 left-1/2 z-40 flex -translate-x-1/2 items-center gap-1 rounded-xl border border-floating-bar-border bg-floating-bar px-3 py-2 text-[12.5px] text-floating-bar-ink shadow-dialog">
            <button
                type="button"
                disabled={busy}
                onClick={onClear}
                aria-label="Clear selection"
                className="inline-flex items-center gap-1.5 rounded px-2 py-1 hover:bg-surface/10 disabled:opacity-50"
            >
                <X className="h-3.5 w-3.5 text-floating-bar-muted" />
                <span className="font-medium tabular-nums">{selectedCount} selected</span>
            </button>
            <span className="mx-1 h-4 w-px bg-floating-bar-border" aria-hidden="true" />
            {canManageSubmissions && (
                <>
                    <button
                        type="button"
                        disabled={busy}
                        onClick={onMarkRead}
                        className="inline-flex items-center gap-1.5 rounded px-2.5 py-1 hover:bg-surface/10 disabled:opacity-50"
                    >
                        <MailOpen className="h-3.5 w-3.5 text-floating-bar-muted" />
                        <span>Mark read</span>
                    </button>
                    <button
                        type="button"
                        disabled={busy}
                        onClick={onMarkSpam}
                        className="inline-flex items-center gap-1.5 rounded px-2.5 py-1 hover:bg-surface/10 disabled:opacity-50"
                    >
                        <ShieldAlert className="h-3.5 w-3.5 text-floating-bar-muted" />
                        <span>Mark spam</span>
                    </button>
                </>
            )}
            {canExportSubmissions && (
                <a
                    href={exportSelectedHref}
                    className="inline-flex items-center gap-1.5 rounded px-2.5 py-1 hover:bg-surface/10"
                >
                    <Download className="h-3.5 w-3.5 text-floating-bar-muted" />
                    <span>Export selected</span>
                </a>
            )}
            {canDeleteSubmissions && (
                <>
                    <span className="mx-1 h-4 w-px bg-floating-bar-border" aria-hidden="true" />
                    <button
                        type="button"
                        disabled={busy}
                        onClick={onRequestDelete}
                        className="inline-flex items-center gap-1.5 rounded px-2.5 py-1 text-floating-bar-danger hover:bg-danger/15 disabled:opacity-50"
                    >
                        <Trash2 className="h-3.5 w-3.5" />
                        <span>Delete</span>
                    </button>
                </>
            )}
        </div>
    );
}
