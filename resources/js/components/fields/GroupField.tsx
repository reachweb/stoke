import { FieldRenderer, gridSpanClassForWidth } from '@/components/fields/FieldRenderer';
import { FieldLocalizationBadges } from '@/components/fields/FieldWrapper';
import { FieldTypeIcon } from '@/components/fields/FieldTypeIcon';
import type { FieldComponentProps } from '@/components/fields/types';
import { usePreviewLinkContext } from '@/components/studio/PreviewLinkContext';
import { isFieldVisible } from '@/lib/conditions';
import { cn } from '@/lib/utils';

/**
 * `group` fieldtype component (`T4.7`): bordered fieldset card rendering nested child
 * fields in a responsive 12-column CSS grid with two-scope `{ root, local }` conditional visibility.
 */
export function GroupField({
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
}: FieldComponentProps<Record<string, unknown> | null | undefined>) {
    const groupData =
        value && typeof value === 'object' && !Array.isArray(value)
            ? (value as Record<string, unknown>)
            : {};
    const effectiveRoot = rootData ?? groupData;
    const childFields = field.fields ?? [];
    const localization = context?.localization;
    const isTopLevel = /^data\.[^.]+$/.test(name);
    const showLocalization = Boolean(isTopLevel && localization?.isLocalized);
    const isInherited = Boolean(
        showLocalization && localization?.nonLocalizableHandles.has(field.handle),
    );
    const { linkedFieldPath } = usePreviewLinkContext();
    const isPreviewLinked = Boolean(linkedFieldPath && linkedFieldPath === name);

    const handleChildChange = (childHandle: string, nextChildVal: unknown) => {
        onChange({
            ...groupData,
            [childHandle]: nextChildVal,
        });
    };

    return (
        <fieldset
            id={id}
            data-field-path={name}
            data-preview-linked={isPreviewLinked ? 'true' : undefined}
            data-localization-state={
                isInherited ? 'inherited' : showLocalization ? 'localizable' : undefined
            }
            disabled={disabled}
            className={cn(
                'rounded-md border p-4',
                isInherited ? 'bg-subtle/60' : 'bg-surface',
                error ? 'border-danger ring-3 ring-danger/15' : 'border-border',
                isPreviewLinked && 'stoke-linked-field',
            )}
        >
            <legend className="flex flex-wrap items-center gap-2 px-1 text-[13px] font-semibold text-ink">
                <FieldTypeIcon type={field.type} />
                <span>
                    {field.display}
                    {field.required && (
                        <span className="ml-0.5 text-ink" aria-hidden="true">
                            *
                        </span>
                    )}
                </span>
                {showLocalization && localization && (
                    <FieldLocalizationBadges
                        handle={field.handle}
                        localization={localization}
                    />
                )}
            </legend>

            {field.instructions && (
                <p className="mb-3 text-xs leading-relaxed text-ink-muted">
                    {field.instructions}
                </p>
            )}

            <div className="grid grid-cols-12 gap-4">
                {childFields.map((child) => {
                    const visible = isFieldVisible(child, {
                        root: effectiveRoot,
                        local: groupData,
                    });
                    if (!visible) return null;

                    const childPath = `${name}.${child.handle}`;
                    return (
                        <div
                            key={child.handle}
                            className={gridSpanClassForWidth(child.width)}
                        >
                            <FieldRenderer
                                field={child}
                                name={childPath}
                                id={`${id}-${child.handle}`}
                                value={groupData[child.handle]}
                                onChange={(nextVal) => handleChildChange(child.handle, nextVal)}
                                onBlur={onBlur}
                                error={getErrorAtPath?.(childPath)}
                                disabled={disabled}
                                rootData={effectiveRoot}
                                localData={groupData}
                                context={context}
                                getErrorAtPath={getErrorAtPath}
                            />
                        </div>
                    );
                })}
            </div>

            {error && (
                <p role="alert" className="mt-2.5 text-xs font-medium text-danger">
                    {error}
                </p>
            )}
        </fieldset>
    );
}
