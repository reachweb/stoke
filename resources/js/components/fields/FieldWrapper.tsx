import * as React from 'react';
import { AlertCircle, AlertTriangle, Globe2, Link2 } from 'lucide-react';
import { FieldTypeIcon } from '@/components/fields/FieldTypeIcon';
import type { FieldLocalizationRenderMeta } from '@/components/fields/types';
import { usePreviewLinkContext } from '@/components/studio/PreviewLinkContext';
import { Label } from '@/components/ui/label';
import { cn } from '@/lib/utils';
import type { FieldType } from '@/types/blueprint';

export const FieldLocalizationContext =
    React.createContext<FieldLocalizationRenderMeta | null>(null);

export interface FieldLocalizationBadgesProps {
    handle: string;
    localization: FieldLocalizationRenderMeta;
}

/**
 * Renders Stoke's multi-site localization field indicators (`T5.8`, Paraframe `frame:1wo4w6opw7`):
 * - Non-localizable fields (`localizable: false`): subtle `Link2` + `Synced from <ORIGIN> origin` badge
 * - Localizable fields (`localizable: true`): subtle `Globe2` + `Localizable` badge, plus an amber
 *   `AlertTriangle` + `Outdated` pill when the origin value changed since the translator's review
 */
export function FieldLocalizationBadges({
    handle,
    localization,
}: FieldLocalizationBadgesProps) {
    if (!localization.isLocalized || handle === 'slug') {
        return null;
    }

    const isInherited = localization.nonLocalizableHandles.has(handle);
    if (isInherited) {
        return (
            <span
                data-testid={`field-inherited-badge-${handle}`}
                className="inline-flex items-center gap-1 rounded-sm border border-border bg-surface px-1.5 py-0.5 font-sans text-[10.5px] font-medium text-ink-muted"
            >
                <Link2 className="h-3 w-3 shrink-0" strokeWidth={1.75} aria-hidden="true" />
                <span>Synced from {localization.originCode} origin</span>
            </span>
        );
    }

    const isOutdated = localization.outdatedHandles.has(handle);

    return (
        <span className="inline-flex items-center gap-1.5 font-sans">
            {isOutdated && (
                <span
                    data-testid={`field-outdated-badge-${handle}`}
                    className="inline-flex items-center gap-1 rounded-sm border border-warning-border bg-warning-soft px-1.5 py-0.5 text-[10.5px] font-medium text-draft"
                >
                    <AlertTriangle
                        className="h-3 w-3 shrink-0"
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                    <span>Outdated</span>
                </span>
            )}
            <span
                data-testid={`field-localizable-badge-${handle}`}
                className="inline-flex items-center gap-1 text-[10.5px] font-medium text-ink-muted"
            >
                <Globe2 className="h-3 w-3 shrink-0" strokeWidth={1.75} aria-hidden="true" />
                <span>Localizable</span>
            </span>
        </span>
    );
}

export interface FieldWrapperProps {
    id: string;
    name: string;
    label: string;
    handle?: string;
    /** Shows the fieldtype's icon before the label. */
    fieldType?: FieldType;
    required?: boolean;
    instructions?: string | null;
    error?: string;
    /** Optional right-aligned header hint (e.g. character counter `58 / 60` or `Optional`, per `frame:f5i469orqq`). */
    headerMeta?: React.ReactNode;
    /** Optional footer meta rendered below the input (e.g. route preview). */
    footerMeta?: React.ReactNode;
    hideLabel?: boolean;
    className?: string;
    children: React.ReactNode;
}

/**
 * Canonical Stoke field chrome shared across all 18 fieldtypes (`T4.6`, `T4.7`, `T5.8`):
 * - 13px medium label + subtle Accent required marker + right-aligned counter/hint
 * - Multi-site localization badges (`Synced from <ORIGIN> origin`, `Localizable`, `Outdated`)
 * - Inline danger error with `AlertCircle` icon (never color alone, Paraframe `frame:dgj56fw6qs`)
 * - `data-field-path` anchor for smooth "Jump to first error" scrolling
 */
export function FieldWrapper({
    id,
    name,
    label,
    handle,
    fieldType,
    required = false,
    instructions,
    error,
    headerMeta,
    footerMeta,
    hideLabel = false,
    className,
    children,
}: FieldWrapperProps) {
    const errorId = `${id}-error`;
    const helpId = `${id}-help`;
    const localization = React.useContext(FieldLocalizationContext);
    const { linkedFieldPath } = usePreviewLinkContext();
    const isPreviewLinked = Boolean(linkedFieldPath && linkedFieldPath === name);

    const isTopLevelField =
        Boolean(handle) && (name === 'bodyMarkdown' || /^data\.[^.]+$/.test(name));
    const showLocalizationChrome = Boolean(
        isTopLevelField && localization?.isLocalized && handle && handle !== 'slug',
    );
    const isInheritedFromOrigin = Boolean(
        showLocalizationChrome && handle && localization?.nonLocalizableHandles.has(handle),
    );
    const isOutdatedField = Boolean(
        showLocalizationChrome &&
            !isInheritedFromOrigin &&
            handle &&
            localization?.outdatedHandles.has(handle),
    );

    return (
        <div
            data-field-path={name}
            data-preview-linked={isPreviewLinked ? 'true' : undefined}
            data-localization-state={
                isInheritedFromOrigin
                    ? 'inherited'
                    : isOutdatedField
                      ? 'outdated'
                      : showLocalizationChrome
                        ? 'localizable'
                        : undefined
            }
            className={cn(
                'group/field space-y-1.5',
                isInheritedFromOrigin && 'rounded-md border border-border bg-subtle/60 p-3',
                isPreviewLinked && 'stoke-linked-field',
                className,
            )}
        >
            {!hideLabel && (
                <div className="flex flex-wrap items-baseline justify-between gap-2">
                    <div className="flex min-w-0 items-baseline gap-1.5">
                        {fieldType && <FieldTypeIcon type={fieldType} className="self-center" />}
                        <Label htmlFor={id} className="truncate">
                            {label}
                            {required && (
                                <span className="ml-0.5 text-ink" aria-hidden="true">
                                    *
                                </span>
                            )}
                        </Label>
                        {handle && (
                            <span className="hidden rounded-sm bg-subtle px-1 font-mono text-[10px] text-ink-muted opacity-0 transition-opacity group-hover/field:opacity-100 sm:inline">
                                {handle}
                            </span>
                        )}
                    </div>
                    {(headerMeta || (showLocalizationChrome && localization && handle)) && (
                        <div className="flex shrink-0 items-center gap-2 font-mono text-[11px] text-ink-muted tabular-nums">
                            {showLocalizationChrome && localization && handle && (
                                <FieldLocalizationBadges
                                    handle={handle}
                                    localization={localization}
                                />
                            )}
                            {headerMeta}
                        </div>
                    )}
                </div>
            )}

            {children}

            {footerMeta}

            {error ? (
                <p
                    id={errorId}
                    role="alert"
                    className="flex items-start gap-1.5 text-xs font-medium leading-snug text-danger"
                >
                    <AlertCircle
                        className="mt-0.5 h-3.5 w-3.5 shrink-0"
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                    <span>{error}</span>
                </p>
            ) : instructions ? (
                <p id={helpId} className="text-xs leading-relaxed text-ink-muted">
                    {instructions}
                </p>
            ) : null}
        </div>
    );
}
