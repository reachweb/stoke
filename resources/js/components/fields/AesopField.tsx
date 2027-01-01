import * as React from 'react';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import type { AesopNode } from '@/lib/aesopCodec';

const loadAesopEditor = () =>
    import('@/components/editor/AesopEditor').then((mod) => ({
        default: mod.AesopEditor,
    }));

let LazyAesopEditor = React.lazy(loadAesopEditor);

function AesopEditorFallback() {
    return (
        <div
            className="min-h-[220px] rounded-md border border-border bg-surface/60 animate-pulse"
            aria-busy="true"
            aria-label="Loading rich text editor"
        />
    );
}

interface AesopErrorBoundaryProps {
    children: React.ReactNode;
}

interface AesopErrorBoundaryState {
    hasError: boolean;
    retryKey: number;
}

class AesopEditorErrorBoundary extends React.Component<
    AesopErrorBoundaryProps,
    AesopErrorBoundaryState
> {
    override state: AesopErrorBoundaryState = { hasError: false, retryKey: 0 };

    static getDerivedStateFromError(): Partial<AesopErrorBoundaryState> {
        return { hasError: true };
    }

    override componentDidCatch(error: Error): void {
        console.error('[Stoke AesopField] Failed to load rich text editor chunk:', error);
    }

    private handleRetry = (): void => {
        // Recreate the lazy wrapper so React does not re-throw the cached rejected promise.
        LazyAesopEditor = React.lazy(loadAesopEditor);
        this.setState((prev) => ({ hasError: false, retryKey: prev.retryKey + 1 }));
    };

    override render(): React.ReactNode {
        if (this.state.hasError) {
            return (
                <div
                    role="alert"
                    className="flex min-h-[160px] flex-col items-start justify-center gap-3 rounded-md border border-destructive/40 bg-destructive/5 p-4 text-sm text-foreground"
                >
                    <p className="font-medium text-destructive">
                        Could not load the rich text editor.
                    </p>
                    <p className="text-xs text-muted-foreground">
                        Your edits in other fields are preserved. Check your connection or retry
                        loading the editor chunk.
                    </p>
                    <div className="flex items-center gap-2">
                        <button
                            type="button"
                            onClick={this.handleRetry}
                            className="rounded-md border border-border bg-background px-3 py-1.5 text-xs font-medium text-foreground hover:bg-muted"
                        >
                            Retry
                        </button>
                        <button
                            type="button"
                            onClick={() => window.location.reload()}
                            className="rounded-md border border-border bg-background px-3 py-1.5 text-xs font-medium text-muted-foreground hover:bg-muted"
                        >
                            Reload page
                        </button>
                    </div>
                </div>
            );
        }
        return (
            <React.Fragment key={this.state.retryKey}>{this.props.children}</React.Fragment>
        );
    }
}

/**
 * `aesop` fieldtype component (`T4.8`): wraps Stoke's Ghost-inspired TipTap v3 `AesopEditor`
 * with Blueprint label/error chrome (hiding the redundant label when the field is the primary
 * `body` / `content` writing canvas in `Entries/Edit`, matching Paraframe `frame:md5jaw9bkw`).
 *
 * Lazily code-splits `AesopEditor` (TipTap + ProseMirror + lowlight) so non-Aesop CP screens
 * (Globals, Taxonomies, Forms, Blueprints, simple Collections) never pay its bundle cost.
 */
export function AesopField({
    field,
    name,
    id,
    value,
    onChange,
    onBlur,
    error,
    disabled,
    rootData,
    context,
    getErrorAtPath,
}: FieldComponentProps<AesopNode[] | string | null | undefined>) {
    const isPrimaryStoryField =
        (field.handle === 'body' || field.handle === 'content') && name === `data.${field.handle}`;
    const placeholder =
        typeof field.config?.placeholder === 'string' && field.config.placeholder.trim()
            ? field.config.placeholder
            : 'Write your story, or type / to insert a block…';

    return (
        <FieldWrapper
            id={id}
            name={name}
            label={field.display}
            handle={field.handle}
            fieldType={field.type}
            required={field.required}
            instructions={field.instructions}
            error={error}
            hideLabel={isPrimaryStoryField}
        >
            <AesopEditorErrorBoundary>
                <React.Suspense fallback={<AesopEditorFallback />}>
                    <LazyAesopEditor
                        id={id}
                        name={name}
                        value={value}
                        onChange={(nodes) => onChange(nodes)}
                        onBlur={onBlur}
                        blocks={field.blocks ?? []}
                        placeholder={placeholder}
                        disabled={disabled}
                        hasError={Boolean(error)}
                        rootData={rootData}
                        context={context}
                        getErrorAtPath={getErrorAtPath}
                    />
                </React.Suspense>
            </AesopEditorErrorBoundary>
        </FieldWrapper>
    );
}
