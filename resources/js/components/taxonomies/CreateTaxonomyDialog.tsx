import * as React from 'react';
import { router } from '@inertiajs/react';
import { toast } from 'sonner';
import {
    CollectionPicker,
    defaultTaxonomyRoute,
    fieldPhrase,
    FormErrorBanner,
    InlineFieldError,
    placeFormErrors,
} from '@/components/taxonomies/shared';
import { Button } from '@/components/ui/button';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Kbd } from '@/components/ui/kbd';
import { Label } from '@/components/ui/label';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { normalizeValidationErrors, precognitiveValidate } from '@/lib/precognition';
import type { TaxonomyCollectionOption } from '@/types/blueprint';

function slugifyTaxonomyHandle(input: string): string {
    return input
        .toLowerCase()
        .trim()
        .replace(/[^a-z0-9]+/g, '_')
        .replace(/^_+|_+$/g, '')
        .slice(0, 64);
}

/** Create taxonomy dialog (`frame:lm573eacke`). Mount it only while open so its state starts fresh. */
export function CreateTaxonomyDialog({
    createUrl,
    cpPrefix,
    collectionOptions,
    onClose,
    onCloseAutoFocus,
}: {
    createUrl: string;
    cpPrefix: string;
    collectionOptions: TaxonomyCollectionOption[];
    onClose: () => void;
    onCloseAutoFocus?: (event: Event) => void;
}) {
    const [title, setTitle] = React.useState('');
    const [handle, setHandle] = React.useState('');
    const [handleTouched, setHandleTouched] = React.useState(false);
    const [route, setRoute] = React.useState('');
    const [collections, setCollections] = React.useState<string[]>([]);
    const [errors, setErrors] = React.useState<Record<string, string>>({});
    const [creating, setCreating] = React.useState(false);
    // Empty when the user may not link collections (or there are none to link).
    const canLinkCollections = collectionOptions.length > 0;
    const precogRef = React.useRef<AbortController | null>(null);

    React.useEffect(() => () => precogRef.current?.abort(), []);

    const setError = React.useCallback((field: string, message: string | null) => {
        setErrors((prev) => {
            if (message) return { ...prev, [field]: message };
            if (!(field in prev)) return prev;
            const next = { ...prev };
            delete next[field];
            return next;
        });
    }, []);

    const buildBody = () => ({
        title: title.trim(),
        handle: handle.trim(),
        route: route.trim() || null,
        ...(canLinkCollections && { collections }),
    });

    const validateOnBlur = (field: 'handle' | 'route') => {
        if (creating) return;
        if (!(field === 'handle' ? handle : route).trim()) {
            setError(field, null);
            return;
        }
        precogRef.current?.abort();
        const controller = new AbortController();
        precogRef.current = controller;
        void precognitiveValidate({
            url: createUrl,
            method: 'POST',
            payload: { ...buildBody(), title: title.trim() || 'Taxonomy' },
            validateOnly: [field],
            signal: controller.signal,
            cpPrefix,
        })
            .then((res) => {
                if (controller.signal.aborted) return;
                if (res.ok) setError(field, null);
                else if (res.status === 422) setError(field, res.errors[field] ?? null);
            })
            .catch(() => {
                // The server checks again on submit.
            });
    };

    const handleSubmit = async (event: React.FormEvent) => {
        event.preventDefault();
        if (creating) return;
        precogRef.current?.abort();

        const body = buildBody();
        const localErrors: Record<string, string> = {};
        if (!body.title) localErrors.title = 'Title is required.';
        if (!/^[a-z0-9_]+$/.test(body.handle)) {
            localErrors.handle =
                'Handle must contain only lowercase letters, digits, and underscores.';
        }
        setErrors(localErrors);
        if (Object.keys(localErrors).length > 0) return;

        setCreating(true);
        try {
            const resp = await cpFetch(
                createUrl,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify(body),
                },
                { cpPrefix },
            );
            const result = (await resp.json().catch(() => ({}))) as {
                indexUrl?: string;
                message?: string;
                errors?: Record<string, unknown>;
            };
            if (!resp.ok) {
                setErrors(
                    placeFormErrors(
                        normalizeValidationErrors(result.errors),
                        ['title', 'handle', 'route', ...(canLinkCollections ? ['collections'] : [])],
                        result.message || 'Could not create the taxonomy.',
                    ),
                );
                return;
            }
            toast.success(result.message || `Created taxonomy "${body.title}".`);
            onClose();
            router.visit(result.indexUrl || `${cpPrefix}/taxonomies/${body.handle}`);
        } catch {
            setErrors({ form: 'Network error while creating the taxonomy. Try again.' });
        } finally {
            setCreating(false);
        }
    };

    const defaultRoute = defaultTaxonomyRoute(handle);

    return (
        <Dialog
            open
            onOpenChange={(open) => {
                if (!open && !creating) onClose();
            }}
        >
            <DialogContent
                onCloseAutoFocus={onCloseAutoFocus}
                className="flex max-h-[calc(100dvh-2rem)] max-w-[480px] flex-col gap-0 overflow-hidden rounded-[12px] p-0"
            >
                <DialogHeader className="px-6 pt-5 pb-0">
                    <DialogTitle>Create taxonomy</DialogTitle>
                    <DialogDescription className="sr-only">
                        Create a taxonomy and choose which collections use it.
                    </DialogDescription>
                </DialogHeader>

                <form
                    onSubmit={(e) => void handleSubmit(e)}
                    noValidate
                    className="flex min-h-0 flex-col"
                >
                    <div className="min-h-0 space-y-5 overflow-y-auto px-6 pt-5 pb-6">
                        {errors.form && <FormErrorBanner>{errors.form}</FormErrorBanner>}

                        <div className="space-y-1.5">
                            <Label htmlFor="taxonomy-title-input">Title</Label>
                            <Input
                                id="taxonomy-title-input"
                                name="title"
                                value={title}
                                onChange={(e) => {
                                    setTitle(e.target.value);
                                    setError('title', null);
                                    if (!handleTouched) {
                                        setHandle(slugifyTaxonomyHandle(e.target.value));
                                        setError('handle', null);
                                    }
                                }}
                                placeholder="Tags"
                                autoFocus
                                required
                                aria-invalid={Boolean(errors.title)}
                                aria-describedby={errors.title ? 'taxonomy-title-error' : undefined}
                            />
                            {errors.title && (
                                <InlineFieldError id="taxonomy-title-error">
                                    {errors.title}
                                </InlineFieldError>
                            )}
                        </div>

                        <div className="space-y-1.5">
                            <Label htmlFor="taxonomy-handle-input">Handle</Label>
                            <Input
                                id="taxonomy-handle-input"
                                name="handle"
                                value={handle}
                                onChange={(e) => {
                                    setHandleTouched(true);
                                    setHandle(e.target.value.toLowerCase().replace(/[^a-z0-9_]/g, ''));
                                    setError('handle', null);
                                }}
                                onBlur={() => validateOnBlur('handle')}
                                placeholder="tags"
                                className="font-mono text-[13px]"
                                required
                                aria-invalid={Boolean(errors.handle)}
                                aria-describedby="taxonomy-handle-help"
                            />
                            {errors.handle ? (
                                <InlineFieldError id="taxonomy-handle-help">
                                    {errors.handle}
                                </InlineFieldError>
                            ) : (
                                <p
                                    id="taxonomy-handle-help"
                                    className="text-[12.5px] leading-[18px] text-ink-secondary"
                                >
                                    Generated from the title.
                                </p>
                            )}
                        </div>

                        <div className="space-y-1.5">
                            <div className="flex items-baseline justify-between">
                                <Label htmlFor="taxonomy-route-input">Route pattern</Label>
                                <span className="text-xs text-ink-muted">Optional</span>
                            </div>
                            <Input
                                id="taxonomy-route-input"
                                name="route"
                                value={route}
                                onChange={(e) => {
                                    setRoute(e.target.value);
                                    setError('route', null);
                                }}
                                onBlur={() => validateOnBlur('route')}
                                placeholder={defaultRoute}
                                className="font-mono text-[13px]"
                                aria-invalid={Boolean(errors.route)}
                                aria-describedby="taxonomy-route-help"
                            />
                            {errors.route ? (
                                <InlineFieldError id="taxonomy-route-help">
                                    {errors.route}
                                </InlineFieldError>
                            ) : (
                                <p
                                    id="taxonomy-route-help"
                                    className="text-[12.5px] leading-[18px] text-ink-secondary"
                                >
                                    Leave empty to use {defaultRoute}.
                                </p>
                            )}
                        </div>

                        {canLinkCollections && (
                            <CollectionPicker
                                idPrefix="create-taxonomy"
                                options={collectionOptions}
                                selected={collections}
                                onChange={(next) => {
                                    setCollections(next);
                                    setError('collections', null);
                                }}
                                disabled={creating}
                                error={errors.collections}
                                description={`Choosing a collection adds ${fieldPhrase(title)} to its entries.`}
                            />
                        )}
                    </div>

                    <div className="flex shrink-0 items-center justify-end gap-2 border-t border-border bg-canvas px-6 py-3.5">
                        <Button
                            type="button"
                            variant="outline"
                            onClick={onClose}
                            disabled={creating}
                            className="gap-1.5"
                        >
                            <span>Cancel</span>
                            <Kbd>Esc</Kbd>
                        </Button>
                        <Button type="submit" disabled={creating}>
                            {creating ? 'Creating…' : 'Create taxonomy'}
                        </Button>
                    </div>
                </form>
            </DialogContent>
        </Dialog>
    );
}
