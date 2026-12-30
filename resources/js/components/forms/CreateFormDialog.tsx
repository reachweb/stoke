import * as React from 'react';
import { router } from '@inertiajs/react';
import {
    CalendarCheck,
    FileText,
    Loader2,
    Lock,
    LockOpen,
    Mail,
    MessageSquare,
} from 'lucide-react';
import { toast } from 'sonner';
import { Button } from '@/components/ui/button';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Kbd } from '@/components/ui/kbd';
import { Label } from '@/components/ui/label';
import { Switch } from '@/components/ui/switch';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { cn } from '@/lib/utils';

export interface CreateFormDialogProps {
    open: boolean;
    onOpenChange: (open: boolean) => void;
    cpPrefix: string;
}

type StarterKey = 'blank' | 'contact' | 'event_rsvp' | 'newsletter';

const STARTER_OPTIONS: ReadonlyArray<{
    key: StarterKey;
    label: string;
    description: string;
    icon: typeof FileText;
}> = [
    {
        key: 'blank',
        label: 'Blank',
        description: 'Start with no fields',
        icon: FileText,
    },
    {
        key: 'contact',
        label: 'Contact',
        description: 'Name, email, message',
        icon: MessageSquare,
    },
    {
        key: 'event_rsvp',
        label: 'Event RSVP',
        description: 'Attendance and guests',
        icon: CalendarCheck,
    },
    {
        key: 'newsletter',
        label: 'Newsletter signup',
        description: 'Email and consent',
        icon: Mail,
    },
];

function slugifyHandle(input: string): string {
    return input
        .toLowerCase()
        .trim()
        .replace(/[^a-z0-9]+/g, '_')
        .replace(/^_+|_+$/g, '')
        .slice(0, 64);
}

/**
 * Create Form modal dialog matching Paraframe `F3` (`frame:wvryf9ada4`):
 * - 480px width, 12px radius, Title input, mono Handle input with inline Lock toggle
 * - 2×2 starter template selector cards (selected card uses coral border & soft coral fill)
 * - "Store submissions in database" coral switch
 * - Footer: `Cancel [Esc]` + Ink primary `Create form`
 */
export function CreateFormDialog({ open, onOpenChange, cpPrefix }: CreateFormDialogProps) {
    const [title, setTitle] = React.useState('');
    const [handle, setHandle] = React.useState('');
    const [handleLocked, setHandleLocked] = React.useState(true);
    const [starter, setStarter] = React.useState<StarterKey>('contact');
    const [store, setStore] = React.useState(true);
    const [submitting, setSubmitting] = React.useState(false);
    const [errors, setErrors] = React.useState<Record<string, string>>({});

    React.useEffect(() => {
        if (open) {
            setTitle('');
            setHandle('');
            setHandleLocked(true);
            setStarter('contact');
            setStore(true);
            setErrors({});
        }
    }, [open]);

    const handleTitleChange = (value: string) => {
        setTitle(value);
        if (handleLocked) {
            setHandle(slugifyHandle(value));
        }
        if (errors.title) {
            setErrors((prev) => ({ ...prev, title: '' }));
        }
    };

    const handleSubmit = async (e: React.FormEvent) => {
        e.preventDefault();
        const trimmedTitle = title.trim();
        const trimmedHandle = handle.trim().toLowerCase();
        const nextErrors: Record<string, string> = {};
        if (!trimmedTitle) nextErrors.title = 'Form title is required.';
        if (!trimmedHandle) nextErrors.handle = 'Form handle is required.';
        if (Object.keys(nextErrors).length > 0) {
            setErrors(nextErrors);
            return;
        }

        setSubmitting(true);
        setErrors({});
        try {
            const resp = await cpFetch(`${cpPrefix}/forms`, {
                method: 'POST',
                headers: buildJsonHeaders(),
                body: JSON.stringify({
                    title: trimmedTitle,
                    handle: trimmedHandle,
                    starter,
                    store,
                }),
            });
            const data = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                redirectUrl?: string;
                message?: string;
                errors?: Record<string, string[] | string>;
            };

            if (!resp.ok) {
                const mapped: Record<string, string> = {};
                if (data.errors) {
                    for (const [k, v] of Object.entries(data.errors)) {
                        mapped[k] = Array.isArray(v) ? (v[0] ?? '') : String(v);
                    }
                }
                if (Object.keys(mapped).length > 0) {
                    setErrors(mapped);
                } else {
                    toast.error(data.message ?? 'Could not create form.');
                }
                return;
            }

            onOpenChange(false);
            toast.success(`Created form "${trimmedTitle}".`);
            router.visit(data.redirectUrl ?? `${cpPrefix}/forms/${trimmedHandle}/builder`);
        } catch {
            toast.error('Network error while creating form.');
        } finally {
            setSubmitting(false);
        }
    };

    return (
        <Dialog open={open} onOpenChange={onOpenChange}>
            <DialogContent className="sm:max-w-[480px] rounded-xl p-6">
                <DialogHeader>
                    <DialogTitle className="text-[16px] font-semibold text-ink">
                        New form
                    </DialogTitle>
                    <DialogDescription className="sr-only">
                        Create a new flat-file form with an optional starter template.
                    </DialogDescription>
                </DialogHeader>

                <form onSubmit={handleSubmit} className="space-y-4 pt-1">
                    <div className="space-y-1.5">
                        <Label htmlFor="create-form-title">Title</Label>
                        <Input
                            id="create-form-title"
                            value={title}
                            onChange={(e) => handleTitleChange(e.target.value)}
                            placeholder="Workshop RSVP"
                            autoFocus
                            aria-invalid={Boolean(errors.title)}
                        />
                        {errors.title && (
                            <p className="text-xs text-danger">{errors.title}</p>
                        )}
                    </div>

                    <div className="space-y-1.5">
                        <Label htmlFor="create-form-handle">Handle</Label>
                        <div className="relative">
                            <Input
                                id="create-form-handle"
                                value={handle}
                                readOnly={handleLocked}
                                onChange={(e) => {
                                    setHandle(e.target.value.toLowerCase());
                                    if (errors.handle) {
                                        setErrors((prev) => ({ ...prev, handle: '' }));
                                    }
                                }}
                                placeholder="workshop_rsvp"
                                className={cn(
                                    'pr-9 font-mono text-[13px]',
                                    handleLocked && 'bg-subtle text-ink-secondary',
                                )}
                                aria-invalid={Boolean(errors.handle)}
                            />
                            <button
                                type="button"
                                onClick={() => setHandleLocked((prev) => !prev)}
                                aria-label={handleLocked ? 'Unlock handle' : 'Lock handle to title'}
                                title={handleLocked ? 'Unlock to edit handle' : 'Lock handle to title'}
                                className="absolute top-1/2 right-2 -translate-y-1/2 rounded p-1 text-ink-muted hover:bg-interactive-hover hover:text-ink"
                            >
                                {handleLocked ? (
                                    <Lock className="h-3.5 w-3.5" aria-hidden="true" />
                                ) : (
                                    <LockOpen className="h-3.5 w-3.5" aria-hidden="true" />
                                )}
                            </button>
                        </div>
                        <p className="text-[12px] text-ink-muted">
                            {handleLocked
                                ? 'Generated from the title. Unlock to edit.'
                                : 'Lowercase letters, numbers, and underscores only.'}
                        </p>
                        {errors.handle && (
                            <p className="text-xs text-danger">{errors.handle}</p>
                        )}
                    </div>

                    <div className="space-y-2">
                        <Label>Starter template</Label>
                        <div className="grid grid-cols-2 gap-2.5">
                            {STARTER_OPTIONS.map((opt) => {
                                const Icon = opt.icon;
                                const selected = starter === opt.key;
                                return (
                                    <button
                                        key={opt.key}
                                        type="button"
                                        onClick={() => setStarter(opt.key)}
                                        aria-pressed={selected}
                                        className={cn(
                                            'flex items-start gap-2.5 rounded-lg border p-3 text-left transition-colors',
                                            selected
                                                ? 'border-signal bg-accent-soft/70 text-ink'
                                                : 'border-border bg-surface text-ink-secondary hover:border-border-strong hover:bg-subtle/60',
                                        )}
                                    >
                                        <Icon
                                            className={cn(
                                                'mt-0.5 h-4 w-4 shrink-0',
                                                selected ? 'text-signal-strong' : 'text-ink-muted',
                                            )}
                                            strokeWidth={1.75}
                                            aria-hidden="true"
                                        />
                                        <div className="min-w-0">
                                            <div className="text-[13px] font-medium text-ink">
                                                {opt.label}
                                            </div>
                                            <div className="text-[11.5px] leading-snug text-ink-muted">
                                                {opt.description}
                                            </div>
                                        </div>
                                    </button>
                                );
                            })}
                        </div>
                    </div>

                    <div className="flex items-start justify-between gap-4 pt-1">
                        <div className="space-y-0.5">
                            <Label htmlFor="create-form-store" className="text-[13px] font-medium">
                                Store submissions in database
                            </Label>
                            <p className="text-[12px] leading-snug text-ink-muted">
                                Turn off to pass directly to email or webhooks without storing visitor data.
                            </p>
                        </div>
                        <Switch
                            id="create-form-store"
                            checked={store}
                            onCheckedChange={setStore}
                            className="mt-0.5 data-[state=checked]:bg-signal"
                        />
                    </div>

                    <DialogFooter className="pt-2">
                        <Button
                            type="button"
                            variant="outline"
                            onClick={() => onOpenChange(false)}
                            disabled={submitting}
                            className="gap-1.5"
                        >
                            <span>Cancel</span>
                            <Kbd>Esc</Kbd>
                        </Button>
                        <Button type="submit" disabled={submitting}>
                            {submitting && (
                                <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" aria-hidden="true" />
                            )}
                            Create form
                        </Button>
                    </DialogFooter>
                </form>
            </DialogContent>
        </Dialog>
    );
}
