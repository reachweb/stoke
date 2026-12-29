import * as React from 'react';
import { Controller, useWatch, type Path, type UseFormReturn } from 'react-hook-form';
import { FieldRenderer, gridSpanClassForWidth } from '@/components/fields/FieldRenderer';
import { FieldLocalizationContext } from '@/components/fields/FieldWrapper';
import type { FieldRenderContext } from '@/components/fields/types';
import { flattenFormErrors } from '@/lib/blueprintResolver';
import { isFieldVisible } from '@/lib/conditions';
import { cn } from '@/lib/utils';
import type {
    BlueprintSectionDef,
    EntryFormValues,
    ResolvedBlueprintDef,
    ResolvedFieldDef,
} from '@/types/blueprint';

/**
 * Resolves a dot-notation error path (e.g. `data.seo.meta_title` or indexed relation arrays
 * like `data.related.0`) from `formState.errors`.
 */
export function getErrorMessageAtPath(errors: unknown, dotPath: string): string | undefined {
    if (!errors || typeof errors !== 'object' || !dotPath) return undefined;
    const parts = dotPath.split('.').filter(Boolean);
    let cursor: unknown = errors;
    for (const part of parts) {
        if (!cursor || typeof cursor !== 'object') return undefined;
        cursor = (cursor as Record<string, unknown>)[part];
    }
    if (cursor && typeof cursor === 'object' && 'message' in cursor) {
        const msg = (cursor as { message?: unknown }).message;
        return typeof msg === 'string' && msg.length > 0 ? msg : undefined;
    }
    if (Array.isArray(cursor)) {
        for (const item of cursor) {
            if (item && typeof item === 'object' && 'message' in item) {
                const msg = (item as { message?: unknown }).message;
                if (typeof msg === 'string' && msg.length > 0) {
                    return msg;
                }
            }
        }
    }
    return undefined;
}

/**
 * Counts how many flattened form errors belong to fields in `section`.
 */
export function countSectionErrors(
    section: BlueprintSectionDef,
    flattenedErrors: ReadonlyArray<{ path: string; message: string }>,
): number {
    const handles = new Set(section.fields.map((f) => f.handle));
    let count = 0;
    for (const err of flattenedErrors) {
        if (!err.path.startsWith('data.')) continue;
        const topHandle = err.path.slice('data.'.length).split('.')[0];
        if (handles.has(topHandle)) {
            count += 1;
        }
    }
    return count;
}

/**
 * Counts populated fields in a section (for clean neutral count pills like `SEO 2` in
 * Paraframe `frame:8b0s8m1xx1`, `frame:mi2f83c8z3`, `frame:av7yt46j02`).
 */
export function countSectionPopulatedFields(
    section: BlueprintSectionDef,
    data: Record<string, unknown>,
    excludeHandles?: ReadonlySet<string>,
): number {
    let count = 0;
    for (const field of section.fields) {
        if (excludeHandles?.has(field.handle)) continue;
        const val = data[field.handle];
        if (val === null || val === undefined || val === '' || val === false) continue;
        if (Array.isArray(val) && val.length === 0) continue;
        if (typeof val === 'object' && !Array.isArray(val) && Object.keys(val).length === 0) {
            continue;
        }
        count += 1;
    }
    return count;
}

/**
 * Locates which section or inspector hosts `errorPath` so the editor can automatically
 * switch tabs or open the collapsed Meta Inspector before scrolling to the field.
 */
export function findSectionForErrorPath(
    blueprint: ResolvedBlueprintDef,
    errorPath: string,
): { placement: 'main' | 'sidebar' | 'inspector'; sectionKey: string | null } {
    if (
        errorPath === 'slug' ||
        errorPath === 'meta.slug' ||
        errorPath === 'status' ||
        errorPath === 'publishedAt'
    ) {
        return { placement: 'inspector', sectionKey: null };
    }
    const stripped = errorPath.startsWith('data.') ? errorPath.slice('data.'.length) : errorPath;
    const topHandle = stripped.split('.')[0];
    for (const section of blueprint.sections) {
        if (section.fields.some((f) => f.handle === topHandle)) {
            return { placement: section.placement, sectionKey: section.key };
        }
    }
    return { placement: 'main', sectionKey: blueprint.sections[0]?.key ?? null };
}

export interface BlueprintSectionTabsProps {
    sections: readonly BlueprintSectionDef[];
    activeSectionKey: string;
    onSelectSection: (sectionKey: string) => void;
    flattenedErrors: ReadonlyArray<{ path: string; message: string }>;
    data: Record<string, unknown>;
    excludeHandles?: ReadonlySet<string>;
    extra?: React.ReactNode;
    className?: string;
}

/**
 * Horizontal Section Tabs bar (`frame:8b0s8m1xx1`, `frame:dgj56fw6qs`, `frame:f5i469orqq`):
 * displays per-tab red error count badges when validation fails, or subtle populated counts
 * on secondary sections when clean.
 */
export function BlueprintSectionTabs({
    sections,
    activeSectionKey,
    onSelectSection,
    flattenedErrors,
    data,
    excludeHandles,
    extra,
    className,
}: BlueprintSectionTabsProps) {
    return (
        <div
            className={cn(
                'flex min-h-[44px] items-center justify-between gap-3 border-b border-border bg-surface px-4 lg:px-6',
                className,
            )}
        >
            <div
                role="tablist"
                aria-label="Entry sections"
                className="flex min-w-0 items-center gap-1 overflow-x-auto"
            >
                {sections.map((section, idx) => {
                    const active = section.key === activeSectionKey;
                    const errCount = countSectionErrors(section, flattenedErrors);
                    const populatedCount =
                        idx > 0
                            ? countSectionPopulatedFields(section, data, excludeHandles)
                            : 0;

                    return (
                        <button
                            key={section.key}
                            type="button"
                            role="tab"
                            aria-selected={active}
                            id={`section-tab-${section.key}`}
                            aria-controls={`section-panel-${section.key}`}
                            onClick={() => onSelectSection(section.key)}
                            className={cn(
                                'relative inline-flex h-[44px] shrink-0 items-center gap-1.5 whitespace-nowrap px-3 text-[13px] font-medium transition-colors cursor-pointer',
                                'focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-border-focus',
                                active ? 'text-ink' : 'text-ink-muted hover:text-ink-secondary',
                            )}
                        >
                            <span>{section.display}</span>

                            {errCount > 0 ? (
                                <span
                                    data-testid={`tab-error-badge-${section.key}`}
                                    aria-label={`${errCount} validation ${errCount === 1 ? 'error' : 'errors'}`}
                                    className="grid h-[18px] min-w-[18px] place-items-center rounded-full bg-danger-fill px-1 text-[11px] font-semibold leading-none text-on-danger tabular-nums"
                                >
                                    {errCount}
                                </span>
                            ) : populatedCount > 0 ? (
                                <span className="inline-flex h-[18px] min-w-[18px] items-center justify-center rounded-sm bg-subtle px-1 text-[11px] font-medium leading-none text-ink-muted tabular-nums">
                                    {populatedCount}
                                </span>
                            ) : null}

                            {active && (
                                <span
                                    className="absolute inset-x-2 bottom-0 h-[2px] rounded-full bg-signal"
                                    aria-hidden="true"
                                />
                            )}
                        </button>
                    );
                })}
            </div>

            {extra && <div className="shrink-0">{extra}</div>}
        </div>
    );
}

export interface BlueprintFormProps {
    blueprint: ResolvedBlueprintDef;
    form: UseFormReturn<EntryFormValues>;
    context?: FieldRenderContext;
    /** Filter sections by placement (`main`, `sidebar`, or `all`). */
    placement?: 'main' | 'sidebar' | 'all';
    /** Controlled active section tab key (for `placement="main"` / `"all"`). */
    activeTab?: string;
    onActiveTabChange?: (sectionKey: string) => void;
    /** When true, omits the built-in tab strip (e.g., when parent renders `BlueprintSectionTabs` sticky above scroll). */
    hideTabBar?: boolean;
    /** Field handles rendered outside the form grid (e.g., promoted borderless display `title`). */
    excludeFieldHandles?: readonly string[];
    disabled?: boolean;
    /** Unique prefix for DOM input IDs (avoids collisions between main editor & SlideoutDrawer). */
    idPrefix?: string;
    /** Optional content inserted above a section's field grid. */
    renderSectionHeader?: (section: BlueprintSectionDef) => React.ReactNode;
    /** Optional content inserted below a section's field grid (e.g., SEO Search Result Preview). */
    renderSectionFooter?: (section: BlueprintSectionDef) => React.ReactNode;
    /** Optional right-side slot rendered inside the built-in tab bar. */
    tabBarExtra?: React.ReactNode;
    className?: string;
}

/**
 * Dynamic Blueprint-to-Form Renderer (`T4.6`):
 * - Consumes Stoke's resolved `sections` and `fields`
 * - Enforces responsive 12-column field widths (`25 | 33 | 50 | 66 | 75 | 100`)
 * - Evaluates `show_when` / `hide_when` reactively via `useWatch`
 * - Renders horizontal section tabs with per-tab error count badges (`frame:dgj56fw6qs`)
 */
export function BlueprintForm({
    blueprint,
    form,
    context,
    placement = 'all',
    activeTab,
    onActiveTabChange,
    hideTabBar = false,
    excludeFieldHandles,
    disabled = false,
    idPrefix = 'field',
    renderSectionHeader,
    renderSectionFooter,
    tabBarExtra,
    className,
}: BlueprintFormProps) {
    const excludeSet = React.useMemo(
        () => new Set(excludeFieldHandles ?? []),
        [excludeFieldHandles],
    );

    const sections = React.useMemo(() => {
        if (placement === 'all') return blueprint.sections;
        return blueprint.sections.filter((s) => s.placement === placement);
    }, [blueprint.sections, placement]);

    const [internalTab, setInternalTab] = React.useState<string>(sections[0]?.key ?? '');
    const currentTab = activeTab ?? internalTab;

    React.useEffect(() => {
        if (sections.length === 0) return;
        if (!sections.some((s) => s.key === currentTab)) {
            const firstKey = sections[0].key;
            if (onActiveTabChange) {
                onActiveTabChange(firstKey);
            } else {
                setInternalTab(firstKey);
            }
        }
    }, [sections, currentTab, onActiveTabChange]);

    const handleSelectTab = React.useCallback(
        (key: string) => {
            if (onActiveTabChange) {
                onActiveTabChange(key);
            } else {
                setInternalTab(key);
            }
        },
        [onActiveTabChange],
    );

    const watchedData =
        (useWatch({ control: form.control, name: 'data' }) as
            | Record<string, unknown>
            | undefined) ?? {};

    const flattenedErrors = React.useMemo(
        () => flattenFormErrors(form.formState.errors),
        [form.formState.errors],
    );

    const getErrorAtPath = React.useCallback(
        (dotPath: string) => getErrorMessageAtPath(form.formState.errors, dotPath),
        [form.formState.errors],
    );

    const useTabs = placement !== 'sidebar' && sections.length > 1;
    const sectionsToRender = useTabs
        ? sections.filter((s) => s.key === currentTab)
        : sections;

    const renderFieldControl = (field: ResolvedFieldDef) => {
        const dotPath = `data.${field.handle}` as Path<EntryFormValues>;
        const fieldId = `${idPrefix}-${field.handle}`;
        const isInheritedFromOrigin = Boolean(
            context?.localization?.isLocalized &&
                context.localization.nonLocalizableHandles.has(field.handle),
        );

        return (
            <Controller
                key={field.handle}
                control={form.control}
                name={dotPath}
                render={({ field: rhfField }) => (
                    <FieldRenderer
                        field={field}
                        name={`data.${field.handle}`}
                        id={fieldId}
                        value={rhfField.value}
                        onChange={(nextVal) => rhfField.onChange(nextVal)}
                        onBlur={rhfField.onBlur}
                        error={getErrorAtPath(`data.${field.handle}`)}
                        disabled={disabled || isInheritedFromOrigin}
                        rootData={watchedData}
                        localData={watchedData}
                        context={context}
                        getErrorAtPath={getErrorAtPath}
                    />
                )}
            />
        );
    };

    if (sections.length === 0) {
        return null;
    }

    return (
        <FieldLocalizationContext.Provider value={context?.localization ?? null}>
            <div className={cn('space-y-5', className)}>
            {useTabs && !hideTabBar && (
                <BlueprintSectionTabs
                    sections={sections}
                    activeSectionKey={currentTab}
                    onSelectSection={handleSelectTab}
                    flattenedErrors={flattenedErrors}
                    data={watchedData}
                    excludeHandles={excludeSet}
                    extra={tabBarExtra}
                    className="-mx-6 -mt-5 mb-5"
                />
            )}

            {sectionsToRender.map((section) => {
                const visibleFields = section.fields.filter(
                    (f) =>
                        !excludeSet.has(f.handle) &&
                        isFieldVisible(f, { root: watchedData, local: watchedData }),
                );

                return (
                    <section
                        key={section.key}
                        role={useTabs ? 'tabpanel' : undefined}
                        id={useTabs ? `section-panel-${section.key}` : undefined}
                        aria-labelledby={useTabs ? `section-tab-${section.key}` : undefined}
                        className="space-y-5"
                    >
                        {renderSectionHeader?.(section)}

                        {placement === 'sidebar' && sections.length > 1 && (
                            <div className="text-[11px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                                {section.display}
                            </div>
                        )}

                        {visibleFields.length > 0 && (
                            <div
                                className={cn(
                                    placement === 'sidebar'
                                        ? 'space-y-4'
                                        : 'grid grid-cols-12 gap-5',
                                )}
                            >
                                {visibleFields.map((field) =>
                                    placement === 'sidebar' ? (
                                        <div key={field.handle}>{renderFieldControl(field)}</div>
                                    ) : (
                                        <div
                                            key={field.handle}
                                            className={gridSpanClassForWidth(field.width)}
                                        >
                                            {renderFieldControl(field)}
                                        </div>
                                    ),
                                )}
                            </div>
                        )}

                        {renderSectionFooter?.(section)}
                    </section>
                );
            })}
            </div>
        </FieldLocalizationContext.Provider>
    );
}
