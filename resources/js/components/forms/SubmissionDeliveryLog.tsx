import * as React from 'react';
import {
    AlertCircle,
    CheckCircle2,
    ChevronDown,
    ChevronRight,
    Clock,
    Hash,
    Loader2,
    Mail,
    RotateCw,
    Webhook,
} from 'lucide-react';
import { Button } from '@/components/ui/button';
import type { SubmissionDeliveryRowDto } from '@/types/forms';

export interface SubmissionDeliveryLogProps {
    deliveries: SubmissionDeliveryRowDto[];
    onRetry: (deliveryId: string) => Promise<void>;
}

function ChannelIcon({ channel }: { channel: string }) {
    if (channel === 'email') {
        return <Mail className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />;
    }
    if (channel === 'slack') {
        return <Hash className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />;
    }
    return <Webhook className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />;
}

function channelLabel(channel: string): string {
    if (channel === 'email') return 'Email';
    if (channel === 'slack') return 'Slack';
    if (channel === 'webhook') return 'Webhook';
    return channel;
}

/**
 * Collapsible Connect delivery receipt log shown inside `SubmissionDetailSlideout` (`F11`).
 */
export function SubmissionDeliveryLog({
    deliveries,
    onRetry,
}: SubmissionDeliveryLogProps) {
    const [open, setOpen] = React.useState(true);
    const [retryingId, setRetryingId] = React.useState<string | null>(null);

    const deliveredCount = deliveries.filter((d) => d.status === 'delivered').length;
    const failedCount = deliveries.filter((d) => d.status === 'failed').length;
    const pendingCount = deliveries.filter((d) => d.status === 'pending').length;

    const summaryParts: string[] = [];
    if (deliveredCount > 0) summaryParts.push(`${deliveredCount} delivered`);
    if (failedCount > 0) summaryParts.push(`${failedCount} failed`);
    if (pendingCount > 0) summaryParts.push(`${pendingCount} pending`);

    const handleRetry = async (deliveryId: string) => {
        setRetryingId(deliveryId);
        try {
            await onRetry(deliveryId);
        } finally {
            setRetryingId(null);
        }
    };

    return (
        <section className="space-y-2 border-t border-border pt-4">
            <button
                type="button"
                onClick={() => setOpen((p) => !p)}
                className="flex w-full items-center justify-between text-left"
            >
                <div className="flex items-center gap-2">
                    <span className="text-[12.5px] font-semibold text-ink">Deliveries</span>
                    {summaryParts.length > 0 && (
                        <span className="text-[12px] text-ink-muted">
                            {summaryParts.join(', ')}
                        </span>
                    )}
                </div>
                {open ? (
                    <ChevronDown className="h-3.5 w-3.5 text-ink-muted" />
                ) : (
                    <ChevronRight className="h-3.5 w-3.5 text-ink-muted" />
                )}
            </button>

            {open && (
                <div className="overflow-hidden rounded-lg border border-border bg-surface">
                    {deliveries.length === 0 ? (
                        <div className="px-3.5 py-3 text-xs text-ink-muted">
                            No Connect deliveries recorded for this submission.
                        </div>
                    ) : (
                        <div className="divide-y divide-border">
                            {deliveries.map((d) => {
                                const isRetrying = retryingId === d.deliveryId;
                                return (
                                    <div
                                        key={d.deliveryId}
                                        className="flex items-center justify-between gap-2 px-3.5 py-2.5 text-[12.5px]"
                                    >
                                        <div className="flex min-w-0 items-center gap-2">
                                            <ChannelIcon channel={d.channel} />
                                            <span className="truncate font-medium text-ink">
                                                {d.ruleName}
                                            </span>
                                            <span className="shrink-0 text-ink-muted">
                                                · {channelLabel(d.channel)}
                                            </span>
                                        </div>
                                        <div className="flex shrink-0 items-center gap-2">
                                            {d.canRetry && d.status === 'failed' && (
                                                <Button
                                                    type="button"
                                                    variant="outline"
                                                    size="sm"
                                                    className="h-6 gap-1 px-2 text-[11px]"
                                                    disabled={isRetrying}
                                                    onClick={() => void handleRetry(d.deliveryId)}
                                                >
                                                    {isRetrying ? (
                                                        <Loader2 className="h-3 w-3 animate-spin" />
                                                    ) : (
                                                        <RotateCw className="h-3 w-3" />
                                                    )}
                                                    Retry
                                                </Button>
                                            )}

                                            {d.status === 'delivered' ? (
                                                <span className="inline-flex items-center gap-1 text-[12px] font-medium text-published">
                                                    <CheckCircle2 className="h-3.5 w-3.5" />
                                                    Delivered
                                                </span>
                                            ) : d.status === 'failed' ? (
                                                <span
                                                    title={d.errorMessage ?? undefined}
                                                    className="inline-flex items-center gap-1 text-[12px] font-medium text-danger"
                                                >
                                                    <AlertCircle className="h-3.5 w-3.5" />
                                                    Failed
                                                    {d.httpStatus ? ` (${d.httpStatus})` : ''}
                                                </span>
                                            ) : (
                                                <span className="inline-flex items-center gap-1 text-[12px] text-ink-muted">
                                                    <Clock className="h-3.5 w-3.5" />
                                                    Pending
                                                </span>
                                            )}
                                        </div>
                                    </div>
                                );
                            })}
                        </div>
                    )}
                </div>
            )}
        </section>
    );
}
