import * as React from 'react';
import { AesopField } from '@/components/fields/AesopField';
import { AssetField } from '@/components/fields/AssetField';
import { CheckboxesField } from '@/components/fields/CheckboxesField';
import { CodeField } from '@/components/fields/CodeField';
import { ColorField } from '@/components/fields/ColorField';
import { DateField } from '@/components/fields/DateField';
import { EntriesRelationField } from '@/components/fields/EntriesRelationField';
import { FileField } from '@/components/fields/FileField';
import { GroupField } from '@/components/fields/GroupField';
import { LinkField } from '@/components/fields/LinkField';
import { MarkdownField } from '@/components/fields/MarkdownField';
import { NumberField } from '@/components/fields/NumberField';
import { ReplicatorField } from '@/components/fields/ReplicatorField';
import { SelectField } from '@/components/fields/SelectField';
import { SlugField } from '@/components/fields/SlugField';
import { TermsRelationField } from '@/components/fields/TermsRelationField';
import { TextareaField } from '@/components/fields/TextareaField';
import { TextField } from '@/components/fields/TextField';
import { TimeField } from '@/components/fields/TimeField';
import { ToggleField } from '@/components/fields/ToggleField';
import type { FieldComponentProps } from '@/components/fields/types';
import type { AesopNode } from '@/lib/aesopCodec';
import type { LinkFieldValue, ReplicatorBlockValue } from '@/types/blueprint';

/**
 * Maps Stoke Blueprint `width` percentages (`25 | 33 | 50 | 66 | 75 | 100`) to a
 * responsive 12-column Tailwind grid span (`T4.6`).
 */
export function gridSpanClassForWidth(width?: number): string {
    switch (width) {
        case 25:
            return 'col-span-12 md:col-span-3';
        case 33:
            return 'col-span-12 md:col-span-4';
        case 50:
            return 'col-span-12 md:col-span-6';
        case 66:
            return 'col-span-12 md:col-span-8';
        case 75:
            return 'col-span-12 md:col-span-9';
        default:
            return 'col-span-12';
    }
}

/**
 * Dynamic FieldRenderer (`T4.6`, `T4.7`, `T4.8`, `T4.9`, `T4.10`) dispatching Stoke's Blueprint `FieldType`
 * to its corresponding React control.
 */
function FieldRendererImpl(props: FieldComponentProps<unknown>) {
    const { field } = props;

    switch (field.type) {
        case 'text':
            return <TextField {...(props as FieldComponentProps<string | null | undefined>)} />;
        case 'textarea':
            return <TextareaField {...(props as FieldComponentProps<string | null | undefined>)} />;
        case 'markdown':
            return <MarkdownField {...(props as FieldComponentProps<string | null | undefined>)} />;
        case 'slug':
            return <SlugField {...(props as FieldComponentProps<string | null | undefined>)} />;
        case 'number':
            return (
                <NumberField
                    {...(props as FieldComponentProps<number | string | null | undefined>)}
                />
            );
        case 'toggle':
            return <ToggleField {...(props as FieldComponentProps<boolean | null | undefined>)} />;
        case 'select':
            return (
                <SelectField
                    {...(props as FieldComponentProps<string | string[] | null | undefined>)}
                />
            );
        case 'checkboxes':
            return (
                <CheckboxesField
                    {...(props as FieldComponentProps<string[] | null | undefined>)}
                />
            );
        case 'date':
            return <DateField {...(props as FieldComponentProps<string | null | undefined>)} />;
        case 'time':
            return <TimeField {...(props as FieldComponentProps<string | null | undefined>)} />;
        case 'file':
            return (
                <FileField
                    {...(props as FieldComponentProps<string | string[] | null | undefined>)}
                />
            );
        case 'link':
            return (
                <LinkField
                    {...(props as FieldComponentProps<LinkFieldValue | null | undefined>)}
                />
            );
        case 'code':
            return <CodeField {...(props as FieldComponentProps<string | null | undefined>)} />;
        case 'color':
            return <ColorField {...(props as FieldComponentProps<string | null | undefined>)} />;
        case 'group':
            return (
                <GroupField
                    {...(props as FieldComponentProps<Record<string, unknown> | null | undefined>)}
                />
            );
        case 'entries':
            return (
                <EntriesRelationField
                    {...(props as FieldComponentProps<string | string[] | null | undefined>)}
                />
            );
        case 'terms':
            return (
                <TermsRelationField
                    {...(props as FieldComponentProps<string | string[] | null | undefined>)}
                />
            );
        case 'asset':
            return <AssetField {...props} />;
        case 'aesop':
            return (
                <AesopField
                    {...(props as FieldComponentProps<AesopNode[] | string | null | undefined>)}
                />
            );
        case 'replicator':
            return (
                <ReplicatorField
                    {...(props as FieldComponentProps<ReplicatorBlockValue[] | null | undefined>)}
                />
            );
        default:
            return <TextField {...(props as FieldComponentProps<string | null | undefined>)} />;
    }
}

function areFieldRendererPropsEqual(
    prev: FieldComponentProps<unknown>,
    next: FieldComponentProps<unknown>,
): boolean {
    if (
        prev.field !== next.field ||
        prev.name !== next.name ||
        prev.id !== next.id ||
        prev.value !== next.value ||
        prev.error !== next.error ||
        prev.disabled !== next.disabled ||
        prev.onChange !== next.onChange ||
        prev.onBlur !== next.onBlur ||
        prev.context !== next.context ||
        prev.getErrorAtPath !== next.getErrorAtPath
    ) {
        return false;
    }

    switch (next.field.type) {
        case 'group':
        case 'replicator':
        case 'aesop':
            return prev.rootData === next.rootData && prev.localData === next.localData;
        case 'slug': {
            const sourceHandle =
                typeof next.field.config?.from === 'string' && next.field.config.from.trim()
                    ? next.field.config.from.trim()
                    : 'title';
            return prev.rootData?.[sourceHandle] === next.rootData?.[sourceHandle];
        }
        default:
            return true;
    }
}

export const FieldRenderer = React.memo(FieldRendererImpl, areFieldRendererPropsEqual);
