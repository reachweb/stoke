import { ReplicatorBuilder } from '@/components/editor/ReplicatorBuilder';
import type { FieldComponentProps } from '@/components/fields/types';
import type { ReplicatorBlockValue } from '@/types/blueprint';

/**
 * `replicator` fieldtype component (`T4.9`): delegates to `ReplicatorBuilder` with the
 * field's resolved `blocks` schemas and preserves flattened `ReplicatorBlock` wire shape.
 */
export function ReplicatorField({
    field,
    name,
    id,
    value,
    onChange,
    error,
    disabled,
    rootData,
    context,
    getErrorAtPath,
}: FieldComponentProps<ReplicatorBlockValue[] | null | undefined>) {
    return (
        <ReplicatorBuilder
            id={id}
            name={name}
            label={field.display}
            handle={field.handle}
            required={field.required}
            instructions={field.instructions}
            value={value}
            onChange={(next) => onChange(next)}
            allowedBlocks={field.blocks ?? []}
            error={error}
            disabled={disabled}
            rootData={rootData}
            context={context}
            getErrorAtPath={getErrorAtPath}
        />
    );
}
