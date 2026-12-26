import * as React from 'react';
import type { FieldRenderContext } from '@/components/fields/types';
import { useSlideoutStack } from '@/components/studio/SlideoutStackContext';
import type { ElementSummary, HydratedRelations } from '@/types/blueprint';

/** Number of changed leaf fields in react-hook-form `dirtyFields`. */
export function countDirtyKeys(value: unknown): number {
    if (!value || typeof value !== 'object') return value ? 1 : 0;
    return Object.values(value as Record<string, unknown>).reduce<number>(
        (sum, child) => sum + countDirtyKeys(child),
        0,
    );
}

/**
 * Field context for a Blueprint form inside a slideout: keeps the hydrated relation caches and opens
 * related entries as the next slideout layer.
 */
export function useSlideoutFieldContext({
    site,
    collectionHandle,
    collectionTitle,
    routePattern,
    parentUri,
    entryId,
    publishedAt,
    colorPresets,
    parentTitle,
    hydratedRelations,
}: {
    site: string;
    collectionHandle?: string;
    collectionTitle?: string;
    routePattern?: string | null;
    parentUri?: string | null;
    entryId?: string | null;
    publishedAt?: string | null;
    colorPresets?: string[];
    /** Shown as `Opened from: …` in the next layer. */
    parentTitle: string;
    hydratedRelations?: HydratedRelations;
}): FieldRenderContext {
    const { openEntrySlideout } = useSlideoutStack();
    const [entriesByRef, setEntriesByRef] = React.useState(hydratedRelations?.entries ?? {});
    const [termsByRef, setTermsByRef] = React.useState(hydratedRelations?.terms ?? {});
    const [assetsByPath, setAssetsByPath] = React.useState(hydratedRelations?.assets ?? {});

    // Reset during render, not in an effect: chips must never paint a frame with raw ids.
    const [hydratedFrom, setHydratedFrom] = React.useState(hydratedRelations);
    if (hydratedFrom !== hydratedRelations) {
        setHydratedFrom(hydratedRelations);
        setEntriesByRef(hydratedRelations?.entries ?? {});
        setTermsByRef(hydratedRelations?.terms ?? {});
        setAssetsByPath(hydratedRelations?.assets ?? {});
    }

    return React.useMemo<FieldRenderContext>(() => {
        const rememberEntry = (summary: ElementSummary) => {
            setEntriesByRef((prev) => ({
                ...prev,
                [summary.id]: summary,
                [summary.slug]: summary,
            }));
        };
        return {
            site,
            collectionHandle,
            collectionTitle,
            routePattern,
            parentUri,
            entryId,
            publishedAt,
            colorPresets,
            entriesByRef,
            termsByRef,
            assetsByPath,
            onEntrySummaryUpdated: rememberEntry,
            onTermSummaryUpdated: (summary) => {
                setTermsByRef((prev) => ({
                    ...prev,
                    [summary.slug]: summary,
                    [summary.id]: summary,
                }));
            },
            onAssetSummaryUpdated: (asset) => {
                setAssetsByPath((prev) => ({ ...prev, [asset.path]: asset }));
            },
            onOpenEntrySlideout: (summary) => {
                openEntrySlideout({
                    title: `Edit ${summary.blueprintTitle} · ${summary.title}`,
                    parentTitle,
                    collection: summary.collection,
                    entryId: summary.id,
                    jsonUrl: summary.jsonUrl,
                    editUrl: summary.editUrl,
                    onSaved: rememberEntry,
                });
            },
        };
    }, [
        assetsByPath,
        collectionHandle,
        collectionTitle,
        colorPresets,
        entriesByRef,
        entryId,
        openEntrySlideout,
        parentTitle,
        parentUri,
        publishedAt,
        routePattern,
        site,
        termsByRef,
    ]);
}
