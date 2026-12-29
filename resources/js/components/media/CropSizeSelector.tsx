import * as React from 'react';
import { AlertTriangle, Lock, Unlock } from 'lucide-react';
import {
    COMMON_CROP_SIZES,
    computeEffectiveCropOutputSize,
    shapeIconDimensions,
    type SiteCoverPreset,
} from '@/lib/focalPoint';
import { cn } from '@/lib/utils';

export type CropSizeSelection =
    | { kind: 'site'; id: string; label: string; width: number; height: number }
    | { kind: 'common'; id: string; label: string; width: number; height: number }
    | { kind: 'custom' };

function formatNameList(names: string[]): string {
    if (names.length === 0) return '';
    if (names.length === 1) return names[0];
    if (names.length === 2) return `${names[0]} and ${names[1]}`;
    return `${names.slice(0, -1).join(', ')}, and ${names[names.length - 1]}`;
}

interface CropSizeOptionRowProps {
    testId: string;
    label: string;
    requestedWidth: number;
    requestedHeight: number;
    effectiveWidth: number;
    effectiveHeight: number;
    capped: boolean;
    selected: boolean;
    onSelect: () => void;
}

function CropSizeOptionRow({
    testId,
    label,
    requestedWidth,
    requestedHeight,
    effectiveWidth,
    effectiveHeight,
    capped,
    selected,
    onSelect,
}: CropSizeOptionRowProps) {
    const iconDims = shapeIconDimensions(requestedWidth / Math.max(1, requestedHeight));
    return (
        <button
            type="button"
            role="radio"
            aria-checked={selected}
            data-testid={testId}
            onClick={onSelect}
            className={cn(
                'flex min-h-[44px] w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] leading-[18px] transition-colors cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus',
                selected
                    ? 'bg-row-selected text-ink ring-[1.5px] ring-inset ring-signal-strong'
                    : 'text-ink hover:bg-subtle',
            )}
        >
            <span className="grid w-[22px] shrink-0 place-items-center">
                <span
                    style={{
                        width: `${iconDims.width}px`,
                        height: `${iconDims.height}px`,
                    }}
                    className={cn(
                        'block rounded-[2px] border-[1.5px]',
                        selected ? 'border-signal-strong bg-signal' : 'border-ink-muted',
                    )}
                />
            </span>
            <span className="flex min-w-0 flex-1 flex-col md:flex-row md:items-center md:justify-between md:gap-1.5">
                <span className={cn('truncate', selected ? 'font-semibold' : 'font-medium')}>
                    {label}
                </span>
                <span className="shrink-0 text-left md:text-right">
                    <span
                        className={cn(
                            'block whitespace-nowrap font-mono text-[11.5px] tabular-nums md:text-[12px]',
                            selected ? 'text-ink' : 'text-ink-secondary',
                        )}
                    >
                        {requestedWidth} × {requestedHeight}
                    </span>
                    {capped && (
                        <span className="block whitespace-nowrap text-[11px] leading-4 text-ink-secondary">
                            Saves at {effectiveWidth} × {effectiveHeight}
                        </span>
                    )}
                </span>
            </span>
        </button>
    );
}

export interface CropSizeSelectorProps {
    sitePresets: readonly SiteCoverPreset[];
    selection: CropSizeSelection;
    orientedDims: { width: number; height: number };
    ceilingDims: { width: number; height: number };
    customWidthInput: string;
    customHeightInput: string;
    aspectLocked: boolean;
    customInvalid: boolean;
    customWarningText: string | null;
    customShapeAspect: number;
    onSelectSize: (selection: CropSizeSelection) => void;
    onCustomDimensionChange: (axis: 'width' | 'height', value: string) => void;
    onToggleLock: () => void;
}

/**
 * Right/bottom size picker inside `CropImageDialog` (`frame:fc2xwsrfng`, `frame:pla8u0szce`,
 * `frame:gdbwehzl12`): configured site cover presets, common sizes, lockable Custom panel, and
 * the never-enlarge summary note.
 */
export function CropSizeSelector({
    sitePresets,
    selection,
    orientedDims,
    ceilingDims,
    customWidthInput,
    customHeightInput,
    aspectLocked,
    customInvalid,
    customWarningText,
    customShapeAspect,
    onSelectSize,
    onCustomDimensionChange,
    onToggleLock,
}: CropSizeSelectorProps) {
    const cappedSizeNames = React.useMemo(() => {
        const names: string[] = [];
        for (const preset of sitePresets) {
            const eff = computeEffectiveCropOutputSize(
                preset.width,
                preset.height,
                ceilingDims.width,
                ceilingDims.height,
            );
            if (eff.capped) names.push(preset.label);
        }
        for (const common of COMMON_CROP_SIZES) {
            const eff = computeEffectiveCropOutputSize(
                common.width,
                common.height,
                ceilingDims.width,
                ceilingDims.height,
            );
            if (eff.capped) names.push(common.label);
        }
        return names;
    }, [ceilingDims.height, ceilingDims.width, sitePresets]);

    const customShapeDims = shapeIconDimensions(customShapeAspect);

    return (
        <>
            <div
                role="radiogroup"
                aria-label="Crop size"
                className={cn(
                    'grid gap-x-3 md:gap-x-4',
                    sitePresets.length > 0 ? 'grid-cols-2' : 'grid-cols-1',
                )}
            >
                {sitePresets.length > 0 && (
                    <div data-testid="crop-site-sizes" className="min-w-0">
                        <h3 className="mb-1.5 text-[13px] font-semibold leading-5 text-ink">
                            Sizes on this site
                        </h3>
                        <div className="max-h-[212px] space-y-0.5 overflow-y-auto pr-0.5 md:max-h-[216px]">
                            {sitePresets.map((preset) => {
                                const id = `site-${preset.name}`;
                                const eff = computeEffectiveCropOutputSize(
                                    preset.width,
                                    preset.height,
                                    ceilingDims.width,
                                    ceilingDims.height,
                                );
                                return (
                                    <CropSizeOptionRow
                                        key={id}
                                        testId={`crop-size-${id}`}
                                        label={preset.label}
                                        requestedWidth={preset.width}
                                        requestedHeight={preset.height}
                                        effectiveWidth={eff.width}
                                        effectiveHeight={eff.height}
                                        capped={eff.capped}
                                        selected={selection.kind === 'site' && selection.id === id}
                                        onSelect={() =>
                                            onSelectSize({
                                                kind: 'site',
                                                id,
                                                label: preset.label,
                                                width: preset.width,
                                                height: preset.height,
                                            })
                                        }
                                    />
                                );
                            })}
                        </div>
                    </div>
                )}

                <div data-testid="crop-common-sizes" className="min-w-0">
                    <h3 className="mb-1.5 text-[13px] font-semibold leading-5 text-ink">
                        Common sizes
                    </h3>
                    <div className="space-y-0.5">
                        {COMMON_CROP_SIZES.map((common) => {
                            const eff = computeEffectiveCropOutputSize(
                                common.width,
                                common.height,
                                ceilingDims.width,
                                ceilingDims.height,
                            );
                            return (
                                <CropSizeOptionRow
                                    key={common.id}
                                    testId={`crop-size-${common.id}`}
                                    label={common.label}
                                    requestedWidth={common.width}
                                    requestedHeight={common.height}
                                    effectiveWidth={eff.width}
                                    effectiveHeight={eff.height}
                                    capped={eff.capped}
                                    selected={
                                        selection.kind === 'common' && selection.id === common.id
                                    }
                                    onSelect={() =>
                                        onSelectSize({
                                            kind: 'common',
                                            id: common.id,
                                            label: common.label,
                                            width: common.width,
                                            height: common.height,
                                        })
                                    }
                                />
                            );
                        })}
                    </div>
                </div>

                {/* Custom size selector (`frame:fc2xwsrfng` & `frame:pla8u0szce`) */}
                {selection.kind !== 'custom' ? (
                    <button
                        type="button"
                        role="radio"
                        aria-checked={false}
                        data-testid="crop-size-custom"
                        onClick={() => onSelectSize({ kind: 'custom' })}
                        className="col-span-full mt-1 flex min-h-[44px] w-full items-center gap-2.5 rounded-md px-2 text-left text-[13px] text-ink transition-colors hover:bg-subtle cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
                    >
                        <span className="grid w-[22px] shrink-0 place-items-center">
                            <span className="block h-[18px] w-[22px] rounded-[2px] border-[1.5px] border-dashed border-ink-muted" />
                        </span>
                        <span className="font-medium">Custom</span>
                        <span className="ml-auto text-[12px] text-ink-secondary">
                            Type your own width and height
                        </span>
                    </button>
                ) : (
                    <div
                        data-testid="crop-size-custom-panel"
                        className="col-span-full mt-1 rounded-md bg-row-selected p-2 ring-[1.5px] ring-inset ring-signal-strong"
                    >
                        <div className="flex flex-wrap items-center gap-2">
                            <button
                                type="button"
                                role="radio"
                                aria-checked={true}
                                data-testid="crop-size-custom"
                                onClick={() => onSelectSize({ kind: 'custom' })}
                                className="flex min-w-0 flex-1 items-center gap-2.5 text-left text-[13px] font-semibold text-ink cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
                            >
                                <span className="grid w-[22px] shrink-0 place-items-center">
                                    <span
                                        style={{
                                            width: `${customShapeDims.width}px`,
                                            height: `${customShapeDims.height}px`,
                                        }}
                                        className="block rounded-[2px] border-[1.5px] border-signal-strong bg-signal"
                                    />
                                </span>
                                <span>Custom</span>
                            </button>

                            <label className="flex h-11 w-[132px] items-center rounded-sm border border-border-strong bg-surface px-2.5 text-[13px] text-ink-secondary focus-within:outline-2 focus-within:outline-offset-2 focus-within:outline-border-focus md:h-9 md:w-[146px]">
                                <span>Width</span>
                                <input
                                    type="text"
                                    inputMode="numeric"
                                    aria-label="Custom width in pixels"
                                    aria-describedby={
                                        customWarningText ? 'crop-custom-warning' : undefined
                                    }
                                    value={customWidthInput}
                                    onChange={(e) =>
                                        onCustomDimensionChange('width', e.target.value)
                                    }
                                    className="w-0 min-w-0 flex-1 bg-transparent pl-2 pr-1 text-right font-mono text-[13px] tabular-nums text-ink outline-none"
                                />
                                <span>px</span>
                            </label>

                            <button
                                type="button"
                                aria-pressed={aspectLocked}
                                aria-label="Keep the shape"
                                title={
                                    aspectLocked
                                        ? 'Shape locked — click to unlock'
                                        : 'Shape unlocked — click to lock'
                                }
                                data-testid="crop-aspect-lock"
                                onClick={onToggleLock}
                                className={cn(
                                    'grid h-11 w-11 shrink-0 place-items-center rounded-sm border border-border-strong transition-colors md:h-8 md:w-8 cursor-pointer',
                                    aspectLocked
                                        ? 'bg-subtle text-ink'
                                        : 'bg-surface text-ink-muted hover:text-ink',
                                )}
                            >
                                {aspectLocked ? (
                                    <Lock className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                                ) : (
                                    <Unlock className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                                )}
                            </button>

                            <label className="flex h-11 w-[132px] items-center rounded-sm border border-border-strong bg-surface px-2.5 text-[13px] text-ink-secondary focus-within:outline-2 focus-within:outline-offset-2 focus-within:outline-border-focus md:h-9 md:w-[146px]">
                                <span>Height</span>
                                <input
                                    type="text"
                                    inputMode="numeric"
                                    aria-label="Custom height in pixels"
                                    aria-describedby={
                                        customWarningText ? 'crop-custom-warning' : undefined
                                    }
                                    value={customHeightInput}
                                    onChange={(e) =>
                                        onCustomDimensionChange('height', e.target.value)
                                    }
                                    className="w-0 min-w-0 flex-1 bg-transparent pl-2 pr-1 text-right font-mono text-[13px] tabular-nums text-ink outline-none"
                                />
                                <span>px</span>
                            </label>
                        </div>

                        {customInvalid && (
                            <p
                                role="alert"
                                className="mt-1.5 flex items-center gap-1.5 text-[12px] font-medium text-danger md:ml-8"
                            >
                                <AlertTriangle className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                                <span>Enter whole numbers of at least 1 px for width and height.</span>
                            </p>
                        )}

                        {customWarningText && (
                            <p
                                id="crop-custom-warning"
                                data-testid="crop-custom-warning"
                                className="mt-1.5 flex items-center gap-1.5 text-[12px] font-medium text-draft md:ml-8"
                            >
                                <AlertTriangle className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                                <span>{customWarningText}</span>
                            </p>
                        )}

                        <p className="mt-1 text-[12px] leading-[18px] text-ink-secondary md:ml-8">
                            {aspectLocked
                                ? 'Unlock to drag any side of the crop and change the numbers freely.'
                                : 'Drag any side of the crop to change width and height freely.'}
                        </p>
                    </div>
                )}
            </div>

            {/* Never-enlarge note */}
            <p
                data-testid="crop-size-note"
                className="mt-2 text-[12px] leading-[18px] text-ink-secondary"
            >
                {cappedSizeNames.length > 0
                    ? `This photo is ${orientedDims.width} × ${orientedDims.height}. Crops are never enlarged, so ${formatNameList(cappedSizeNames)} ${cappedSizeNames.length === 1 ? 'saves' : 'save'} smaller.`
                    : `This photo is ${orientedDims.width} × ${orientedDims.height}. Crops are never enlarged.`}
            </p>
        </>
    );
}
