import * as React from 'react';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import type { AesopNode } from '@/lib/aesopCodec';

const LazyAesopEditor = React.lazy(() =>
    import('@/components/editor/AesopEditor').then((mod) => ({
        default: mod.AesopEditor,
    })),
);

function AesopEditorFallback() {
    return (
        <div
            className="min-h-[220px] rounded-md border border-border bg-surface/60 animate-pulse"
            aria-busy="true"
            aria-label="Loading rich text editor"
        />
    );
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
        </FieldWrapper>
    );
}
