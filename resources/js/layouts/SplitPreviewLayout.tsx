import * as React from 'react';
import { Group, Panel, Separator, useGroupRef, type Layout } from 'react-resizable-panels';
import { cn } from '@/lib/utils';

const SPLIT_LAYOUT_STORAGE_KEY = 'stoke-split-preview-layout';
const EDITOR_PANEL_ID = 'stoke-split-editor';
const PREVIEW_PANEL_ID = 'stoke-split-preview';

function loadSavedSplitLayout(): Layout {
    const fallback: Layout = { [EDITOR_PANEL_ID]: 50, [PREVIEW_PANEL_ID]: 50 };
    if (typeof window === 'undefined') {
        return fallback;
    }
    try {
        const raw = window.localStorage.getItem(SPLIT_LAYOUT_STORAGE_KEY);
        if (!raw) return fallback;
        const parsed = JSON.parse(raw) as Record<string, unknown>;
        const left = parsed[EDITOR_PANEL_ID];
        const right = parsed[PREVIEW_PANEL_ID];
        if (
            typeof left === 'number' &&
            typeof right === 'number' &&
            Number.isFinite(left) &&
            Number.isFinite(right) &&
            left >= 30 &&
            left <= 72 &&
            right >= 28 &&
            right <= 70 &&
            Math.abs(left + right - 100) <= 1
        ) {
            return { [EDITOR_PANEL_ID]: left, [PREVIEW_PANEL_ID]: right };
        }
    } catch {
        // Ignore storage read errors.
    }
    return fallback;
}

export interface SplitPreviewLayoutProps {
    /** Left pane hosting the Ghost-inspired Entry Editor writing canvas. */
    editorPane: React.ReactNode;
    /** Right pane hosting the live MiniJinja preview toolbar and iframe. */
    previewPane: React.ReactNode;
    className?: string;
}

/**
 * Resizable 50/50 split-screen Live Preview shell (`T5.2`, matching Paraframe `frame:x3jnuw562v`).
 *
 * Built on `react-resizable-panels` v4 (`Group`, `Panel`, `Separator`) with a crisp 1px
 * semantic border divider, centered grip pill, double-click 50/50 reset, and persisted split ratio.
 */
export function SplitPreviewLayout({
    editorPane,
    previewPane,
    className,
}: SplitPreviewLayoutProps) {
    const defaultLayout = React.useMemo(() => loadSavedSplitLayout(), []);
    const groupRef = useGroupRef();

    const handleResetSplit = React.useCallback(() => {
        groupRef.current?.setLayout({ [EDITOR_PANEL_ID]: 50, [PREVIEW_PANEL_ID]: 50 });
    }, [groupRef]);

    const handleLayoutChanged = React.useCallback((layout: Layout) => {
        if (typeof window === 'undefined') return;
        const left = layout[EDITOR_PANEL_ID];
        const right = layout[PREVIEW_PANEL_ID];
        if (typeof left === 'number' && typeof right === 'number') {
            try {
                window.localStorage.setItem(
                    SPLIT_LAYOUT_STORAGE_KEY,
                    JSON.stringify({
                        [EDITOR_PANEL_ID]: Math.round(left * 10) / 10,
                        [PREVIEW_PANEL_ID]: Math.round(right * 10) / 10,
                    }),
                );
            } catch {
                // Ignore storage write errors.
            }
        }
    }, []);

    return (
        <div
            data-split-preview-layout=""
            className={cn('flex min-h-0 flex-1 overflow-hidden', className)}
        >
            <Group
                id="stoke-entry-split-preview"
                groupRef={groupRef}
                orientation="horizontal"
                defaultLayout={defaultLayout}
                onLayoutChanged={handleLayoutChanged}
                className="flex min-h-0 flex-1 overflow-hidden"
            >
                <Panel
                    id={EDITOR_PANEL_ID}
                    defaultSize="50%"
                    minSize="30%"
                    className="flex min-h-0 min-w-0 flex-col overflow-hidden bg-canvas"
                >
                    {editorPane}
                </Panel>

                <Separator
                    id="stoke-split-preview-handle"
                    aria-label="Resize editor and live preview panes"
                    onDoubleClick={handleResetSplit}
                    className={cn(
                        'group relative z-10 flex w-px shrink-0 cursor-col-resize items-center justify-center bg-border transition-colors',
                        'hover:bg-accent focus-visible:outline-2 focus-visible:outline-offset-0 focus-visible:outline-border-focus',
                        'data-[separator=active]:bg-accent',
                    )}
                >
                    <span
                        aria-hidden="true"
                        className={cn(
                            'pointer-events-none flex h-8 w-2 items-center justify-center rounded-full border border-border-strong bg-surface shadow-sm transition-colors',
                            'group-hover:border-accent group-hover:bg-accent-soft',
                            'group-data-[separator=active]:border-accent group-data-[separator=active]:bg-accent-soft',
                        )}
                    >
                        <span className="h-3.5 w-0.5 rounded-full bg-border-strong transition-colors group-hover:bg-accent group-data-[separator=active]:bg-accent" />
                    </span>
                </Separator>

                <Panel
                    id={PREVIEW_PANEL_ID}
                    defaultSize="50%"
                    minSize="28%"
                    className="flex min-h-0 min-w-0 flex-col overflow-hidden bg-subtle"
                >
                    {previewPane}
                </Panel>
            </Group>
        </div>
    );
}
