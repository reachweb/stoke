import { FieldRenderer, gridSpanClassForWidth } from '@/components/fields/FieldRenderer';
import type { FieldComponentProps } from '@/components/fields/types';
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
            disabled={disabled}
            className={cn(
                'rounded-md border bg-surface p-4',
                error ? 'border-danger ring-3 ring-danger/15' : 'border-border',
            )}
        >
            <legend className="px-1 text-[13px] font-semibold text-ink">
                {field.display}
                {field.required && (
                    <span className="ml-0.5 text-accent" aria-hidden="true">
                        *
                    </span>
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
