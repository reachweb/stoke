/**
 * Audio Asset Player & Diarized Transcription Details Inspector (`R8.1` Wave 6, Paraframe `frame:nrjqlojx8t`).
 *
 * Rendered inside the 336px Assets Details inspector when an audio asset is selected:
 * - Full filename + mono format/size/duration metadata
 * - Native-feeling audio player (Play/Pause, keyboard-accessible waveform slider, mono elapsed/total)
 * - Transcribe audio AI action with `AbortController` + active-path isolation against cross-asset races
 * - Diarized speaker segments with crisp mono `[MM:SS]` timestamps (clickable to seek)
 * - Copy transcript & Save to metadata actions writing `.meta/<file>.yaml`
 */

import * as React from 'react';
import {
    Check,
    Copy,
    Loader2,
    Pause,
    Play,
    Save,
} from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import { toast } from 'sonner';
import { Button } from '@/components/ui/button';
import { updateAssetMeta } from '@/lib/assetApi';
import { copyTextToClipboard } from '@/lib/clipboard';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type {
    AudioTranscriptSegmentDto,
    AudioTranscriptionResponse,
} from '@/types/ai';
import type { AssetItemDto } from '@/types/media';

export interface AudioTranscriptInspectorProps {
    asset: AssetItemDto;
    cpPrefix: string;
    canEdit: boolean;
    aiTranscriptionEnabled: boolean;
    onAssetUpdated: (asset: AssetItemDto) => void;
}

const WAVEFORM_BARS = [
    22, 48, 34, 66, 84, 52, 76, 40, 28, 60, 92, 68, 44, 30, 56, 78, 86, 46, 36, 62, 50, 74, 88, 64,
    38, 26, 54, 70, 42, 32, 58, 46, 28, 40, 24,
];
const EMPTY_SEGMENTS: AudioTranscriptSegmentDto[] = [];
const MAX_SIDECAR_TRANSCRIPT_SEGMENTS = 500;
const MAX_SIDECAR_TRANSCRIPT_BYTES = 40 * 1024;
const SIDECAR_FALLBACK_WARNING =
    'Saved full transcript text without per-segment timestamps (sidecar metadata limit reached).';

function utf8ByteLength(value: string): number {
    if (typeof TextEncoder !== 'undefined') {
        return new TextEncoder().encode(value).length;
    }
    return value.length;
}

function formatSecondsMmSs(raw: number | undefined | null): string {
    if (typeof raw !== 'number' || !Number.isFinite(raw) || raw < 0) {
        return '00:00';
    }
    const whole = Math.floor(raw);
    const mins = Math.floor(whole / 60);
    const secs = whole % 60;
    return `${String(mins).padStart(2, '0')}:${String(secs).padStart(2, '0')}`;
}

function getSegmentStart(seg: AudioTranscriptSegmentDto): number {
    return seg.startSeconds ?? seg.start_seconds ?? 0;
}

function getSegmentEnd(seg: AudioTranscriptSegmentDto): number {
    return seg.endSeconds ?? seg.end_seconds ?? getSegmentStart(seg);
}

function extensionUpper(filename: string): string {
    const idx = filename.lastIndexOf('.');
    return idx > 0 ? filename.slice(idx + 1).toUpperCase() : 'AUDIO';
}

function sidecarDisplayPath(assetPath: string): string {
    const clean = assetPath.replace(/^\/+/, '');
    const slashIdx = clean.lastIndexOf('/');
    if (slashIdx === -1) return `.meta/${clean}.yaml`;
    return `${clean.slice(0, slashIdx)}/.meta/${clean.slice(slashIdx + 1)}.yaml`;
}

export function AudioTranscriptInspector({
    asset,
    cpPrefix,
    canEdit,
    aiTranscriptionEnabled,
    onAssetUpdated,
}: AudioTranscriptInspectorProps) {
    const cleanPrefix = cpPrefix.replace(/\/+$/, '');
    const audioRef = React.useRef<HTMLAudioElement | null>(null);
    const activePathRef = React.useRef(asset.path);
    const transcribeAbortRef = React.useRef<AbortController | null>(null);
    const mountedRef = React.useRef(true);

    const [playing, setPlaying] = React.useState(false);
    const [currentTime, setCurrentTime] = React.useState(0);
    const [duration, setDuration] = React.useState(0);

    const [transcriptText, setTranscriptText] = React.useState(asset.transcript ?? '');
    const [segments, setSegments] = React.useState<AudioTranscriptSegmentDto[]>(
        asset.transcriptSegments ?? EMPTY_SEGMENTS,
    );
    const [hasUnsavedTranscript, setHasUnsavedTranscript] = React.useState(false);
    const [transcribing, setTranscribing] = React.useState(false);
    const [savingMeta, setSavingMeta] = React.useState(false);

    const savedSegmentsKey = React.useMemo(
        () => JSON.stringify(asset.transcriptSegments ?? EMPTY_SEGMENTS),
        [asset.transcriptSegments],
    );
    const prevSavedTranscriptRef = React.useRef(`${asset.path}::${asset.transcript ?? ''}::${savedSegmentsKey}`);

    React.useEffect(() => {
        mountedRef.current = true;
        return () => {
            mountedRef.current = false;
            transcribeAbortRef.current?.abort();
        };
    }, []);

    // Split effect #1: ONLY reset/pause player and abort in-flight requests when `asset.path` changes.
    // Prevents unrelated Inertia reloads from pausing audio or zeroing `duration`.
    React.useEffect(() => {
        activePathRef.current = asset.path;
        transcribeAbortRef.current?.abort();
        transcribeAbortRef.current = null;
        if (audioRef.current) {
            audioRef.current.pause();
            audioRef.current.currentTime = 0;
        }
        setPlaying(false);
        setCurrentTime(0);
        setDuration(0);
        setTranscribing(false);
        setSavingMeta(false);
        setTranscriptText(asset.transcript ?? '');
        setSegments(asset.transcriptSegments ?? EMPTY_SEGMENTS);
        setHasUnsavedTranscript(false);
        prevSavedTranscriptRef.current = `${asset.path}::${asset.transcript ?? ''}::${savedSegmentsKey}`;
        // Intentionally trigger strictly on `asset.path` switch.
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [asset.path]);

    // Split effect #2: sync persisted transcript props only when saved data genuinely changed
    // and there is no unsaved freshly-transcribed draft in memory.
    React.useEffect(() => {
        const nextKey = `${asset.path}::${asset.transcript ?? ''}::${savedSegmentsKey}`;
        if (nextKey === prevSavedTranscriptRef.current) return;
        prevSavedTranscriptRef.current = nextKey;
        if (!hasUnsavedTranscript) {
            setTranscriptText(asset.transcript ?? '');
            setSegments(asset.transcriptSegments ?? EMPTY_SEGMENTS);
        }
    }, [asset.path, asset.transcript, asset.transcriptSegments, hasUnsavedTranscript, savedSegmentsKey]);

    const togglePlay = async () => {
        const el = audioRef.current;
        if (!el) return;
        if (playing) {
            el.pause();
            setPlaying(false);
        } else {
            try {
                await el.play();
                setPlaying(true);
            } catch {
                setPlaying(false);
            }
        }
    };

    const seekTo = (rawSeconds: number) => {
        if (!Number.isFinite(rawSeconds)) return;
        const clamped =
            duration > 0 ? Math.min(duration, Math.max(0, rawSeconds)) : Math.max(0, rawSeconds);
        const el = audioRef.current;
        setCurrentTime(clamped);
        if (el) {
            el.currentTime = clamped;
        }
    };

    const handleSliderKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
        if (duration <= 0) return;
        const step = Math.max(5, Math.round(duration * 0.05));
        if (e.key === 'ArrowRight' || e.key === 'ArrowUp') {
            e.preventDefault();
            seekTo(currentTime + step);
        } else if (e.key === 'ArrowLeft' || e.key === 'ArrowDown') {
            e.preventDefault();
            seekTo(currentTime - step);
        } else if (e.key === 'Home') {
            e.preventDefault();
            seekTo(0);
        } else if (e.key === 'End') {
            e.preventDefault();
            seekTo(duration);
        }
    };

    const handleTranscribe = async () => {
        if (!aiTranscriptionEnabled || !canEdit || transcribing) return;
        const requestPath = asset.path;
        transcribeAbortRef.current?.abort();
        const controller = new AbortController();
        transcribeAbortRef.current = controller;
        setTranscribing(true);
        try {
            const resp = await cpFetch(
                `${cleanPrefix}/api/ai/assets/transcribe`,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    signal: controller.signal,
                    body: JSON.stringify({
                        path: requestPath,
                        diarize: true,
                        saveToMeta: false,
                    }),
                },
                { cpPrefix: cleanPrefix },
            );
            if (!mountedRef.current || activePathRef.current !== requestPath) return;

            const body = (await resp.json().catch(() => ({}))) as Partial<AudioTranscriptionResponse>;
            if (!resp.ok || !body.ok) {
                toast.error(body.message || `Transcription failed (${resp.status}).`);
                return;
            }
            setTranscriptText(body.text ?? '');
            setSegments(body.segments ?? []);
            setHasUnsavedTranscript(true);
            toast.success('Audio transcription ready. Review and save to metadata.');
        } catch (err) {
            if (err instanceof DOMException && err.name === 'AbortError') return;
            if (mountedRef.current && activePathRef.current === requestPath) {
                toast.error('Network error while transcribing audio.');
            }
        } finally {
            if (transcribeAbortRef.current === controller) {
                transcribeAbortRef.current = null;
                if (mountedRef.current && activePathRef.current === requestPath) {
                    setTranscribing(false);
                }
            }
        }
    };

    const formattedCopyText = React.useMemo(() => {
        if (segments.length > 0) {
            return segments
                .map((seg) => {
                    const ts = formatSecondsMmSs(getSegmentStart(seg));
                    const spk = seg.speaker ? ` ${seg.speaker}` : '';
                    return `[${ts}]${spk}: ${seg.text}`;
                })
                .join('\n');
        }
        return transcriptText;
    }, [segments, transcriptText]);

    const effectiveTranscript = React.useMemo(
        () => transcriptText.trim() || formattedCopyText.trim(),
        [formattedCopyText, transcriptText],
    );

    const handleCopyTranscript = async () => {
        if (!formattedCopyText.trim()) return;
        const copied = await copyTextToClipboard(formattedCopyText);
        if (copied) {
            toast.success('Copied transcript to clipboard.');
        } else {
            toast.error('Could not copy transcript.');
        }
    };

    const handleSaveToMetadata = async () => {
        if (!canEdit || savingMeta || !effectiveTranscript) return;
        const requestPath = asset.path;
        const metaUrl = `${cleanPrefix}/assets/meta`;
        const segmentsExceedSidecarBudget =
            segments.length > MAX_SIDECAR_TRANSCRIPT_SEGMENTS ||
            (segments.length > 0 &&
                utf8ByteLength(effectiveTranscript) + utf8ByteLength(JSON.stringify(segments)) >
                    MAX_SIDECAR_TRANSCRIPT_BYTES);

        setSavingMeta(true);
        try {
            if (segments.length > 0 && segmentsExceedSidecarBudget) {
                const fallback = await updateAssetMeta({
                    path: requestPath,
                    transcript: effectiveTranscript,
                    transcriptSegments: [],
                    metaUrl,
                });
                if (!mountedRef.current) return;
                onAssetUpdated(fallback.asset);
                if (activePathRef.current === requestPath) {
                    setHasUnsavedTranscript(false);
                    toast.warning(SIDECAR_FALLBACK_WARNING);
                }
                return;
            }

            if (segments.length > 0) {
                const resp = await cpFetch(
                    metaUrl,
                    {
                        method: 'PUT',
                        credentials: 'same-origin',
                        headers: buildJsonHeaders(),
                        body: JSON.stringify({
                            path: requestPath,
                            transcript: effectiveTranscript,
                            transcriptSegments: segments,
                        }),
                    },
                    { cpPrefix: cleanPrefix },
                );
                if (!mountedRef.current) return;

                if (resp.status === 422) {
                    const fallback = await updateAssetMeta({
                        path: requestPath,
                        transcript: effectiveTranscript,
                        transcriptSegments: [],
                        metaUrl,
                    });
                    if (!mountedRef.current) return;
                    onAssetUpdated(fallback.asset);
                    if (activePathRef.current === requestPath) {
                        setHasUnsavedTranscript(false);
                        toast.warning(SIDECAR_FALLBACK_WARNING);
                    }
                    return;
                }

                const body = (await resp.json().catch(() => ({}))) as {
                    ok?: boolean;
                    asset?: AssetItemDto;
                    message?: string;
                };
                if (!mountedRef.current) return;
                if (!resp.ok || !body.asset) {
                    throw new Error(
                        body.message || `Failed to save asset metadata (${resp.status}).`,
                    );
                }
                onAssetUpdated(body.asset);
                if (activePathRef.current === requestPath) {
                    setHasUnsavedTranscript(false);
                    toast.success(`Saved transcript to ${sidecarDisplayPath(requestPath)}.`);
                }
                return;
            }

            const res = await updateAssetMeta({
                path: requestPath,
                transcript: effectiveTranscript,
                transcriptSegments: [],
                metaUrl,
            });
            if (!mountedRef.current) return;
            onAssetUpdated(res.asset);
            if (activePathRef.current === requestPath) {
                setHasUnsavedTranscript(false);
                toast.success(`Saved transcript to ${sidecarDisplayPath(requestPath)}.`);
            }
        } catch (err) {
            if (mountedRef.current && activePathRef.current === requestPath) {
                toast.error(err instanceof Error ? err.message : 'Failed to save transcript.');
            }
        } finally {
            if (mountedRef.current && activePathRef.current === requestPath) {
                setSavingMeta(false);
            }
        }
    };

    const speakerCount = React.useMemo(() => {
        const unique = new Set(
            segments.map((s) => s.speaker?.trim()).filter((s): s is string => Boolean(s)),
        );
        return unique.size;
    }, [segments]);

    const wordCount = React.useMemo(() => {
        const src = effectiveTranscript;
        return src ? src.split(/\s+/).length : 0;
    }, [effectiveTranscript]);

    const hasTranscript = effectiveTranscript.length > 0;
    const progressRatio = duration > 0 ? Math.min(1, Math.max(0, currentTime / duration)) : 0;
    const sidecarPath = sidecarDisplayPath(asset.path);

    return (
        <div data-testid="audio-transcript-inspector" className="space-y-4">
            {/* Hidden native HTML5 audio element */}
            <audio
                ref={audioRef}
                src={asset.url}
                preload="metadata"
                onLoadedMetadata={(e) => {
                    const d = e.currentTarget.duration;
                    setDuration(Number.isFinite(d) && d > 0 ? d : 0);
                }}
                onTimeUpdate={(e) => {
                    const t = e.currentTarget.currentTime;
                    if (Number.isFinite(t) && t >= 0) setCurrentTime(t);
                }}
                onPlay={() => setPlaying(true)}
                onPause={() => setPlaying(false)}
                onEnded={() => setPlaying(false)}
                className="sr-only"
            />

            {/* Full Filename + Mono Meta (`frame:nrjqlojx8t`) */}
            <div className="space-y-1">
                <div
                    data-testid="audio-inspector-filename"
                    className="break-all text-[14px] font-semibold text-ink"
                >
                    {asset.filename}
                </div>
                <div className="font-mono text-[11.5px] text-ink-muted tabular-nums">
                    {extensionUpper(asset.filename)} · {asset.sizeLabel}
                    {duration > 0 ? ` · ${formatSecondsMmSs(duration)}` : ''}
                </div>
            </div>

            {/* Compact Native-Feeling Waveform Player (`frame:nrjqlojx8t`) */}
            <div className="rounded-lg border border-border bg-subtle/40 p-3">
                <div className="flex items-center gap-3">
                    <button
                        type="button"
                        aria-label={playing ? 'Pause audio' : 'Play audio'}
                        onClick={() => void togglePlay()}
                        className="grid h-9 w-9 shrink-0 place-items-center rounded-full bg-accent text-on-accent transition-opacity hover:opacity-90 cursor-pointer"
                    >
                        {playing ? (
                            <Pause className="h-4 w-4 fill-current" aria-hidden="true" />
                        ) : (
                            <Play className="ml-0.5 h-4 w-4 fill-current" aria-hidden="true" />
                        )}
                    </button>

                    <div className="min-w-0 flex-1 space-y-1.5">
                        <div
                            role="slider"
                            aria-label="Audio playback position"
                            aria-valuemin={0}
                            aria-valuemax={Math.round(duration)}
                            aria-valuenow={Math.round(currentTime)}
                            aria-valuetext={`${formatSecondsMmSs(currentTime)} of ${duration > 0 ? formatSecondsMmSs(duration) : 'unknown duration'}`}
                            tabIndex={0}
                            onKeyDown={handleSliderKeyDown}
                            onClick={(e) => {
                                if (duration <= 0) return;
                                const rect = e.currentTarget.getBoundingClientRect();
                                if (rect.width <= 0) return;
                                const pct = Math.min(
                                    1,
                                    Math.max(0, (e.clientX - rect.left) / rect.width),
                                );
                                seekTo(pct * duration);
                            }}
                            className="flex h-8 cursor-pointer items-center gap-[3px] rounded-sm focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
                        >
                            {WAVEFORM_BARS.map((heightPct, idx) => {
                                const played =
                                    idx / WAVEFORM_BARS.length <= progressRatio &&
                                    progressRatio > 0;
                                return (
                                    <span
                                        key={idx}
                                        style={{ height: `${heightPct}%` }}
                                        className={cn(
                                            'flex-1 rounded-full transition-colors',
                                            played ? 'bg-ink' : 'bg-border-strong',
                                        )}
                                    />
                                );
                            })}
                        </div>
                        <div className="flex items-center justify-between font-mono text-[11px] text-ink-muted tabular-nums">
                            <span>{formatSecondsMmSs(currentTime)}</span>
                            <span>{duration > 0 ? formatSecondsMmSs(duration) : '—:—'}</span>
                        </div>
                    </div>
                </div>
            </div>

            {/* Transcript Section (`frame:nrjqlojx8t`) */}
            <div className="space-y-3 border-t border-border pt-3.5">
                <div className="flex items-baseline justify-between gap-2">
                    <h3 className="text-[13px] font-semibold text-ink">Transcript</h3>
                    {wordCount > 0 && (
                        <span className="font-mono text-[11px] text-ink-muted tabular-nums">
                            {wordCount.toLocaleString()} {wordCount === 1 ? 'word' : 'words'}
                        </span>
                    )}
                </div>

                {/* Transcribe AI Action Card */}
                {aiTranscriptionEnabled && canEdit && (
                    <div className="flex items-center justify-between gap-2 rounded-md border border-border bg-surface px-3 py-2.5">
                        <div className="flex min-w-0 items-center gap-2">
                            <AiIcon
                                className="h-4 w-4 shrink-0 text-ai"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                            <div className="min-w-0 leading-tight">
                                <div className="text-[12.5px] font-semibold text-ink">
                                    Transcribe audio
                                </div>
                                <div className="mt-0.5 flex items-center gap-1 text-[11px] text-ink-muted">
                                    {hasTranscript ? (
                                        <>
                                            <Check
                                                className="h-3 w-3 shrink-0 text-published"
                                                strokeWidth={2}
                                                aria-hidden="true"
                                            />
                                            <span className="truncate">
                                                Done
                                                {speakerCount > 0
                                                    ? ` · ${speakerCount} ${speakerCount === 1 ? 'speaker' : 'speakers'} found`
                                                    : ''}
                                            </span>
                                        </>
                                    ) : (
                                        <span>Diarized speaker transcript</span>
                                    )}
                                </div>
                            </div>
                        </div>

                        <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            disabled={transcribing}
                            data-testid="transcribe-audio-btn"
                            onClick={() => void handleTranscribe()}
                            className="h-7 shrink-0 gap-1.5 px-2.5 text-[12px]"
                        >
                            {transcribing && (
                                <Loader2 className="h-3 w-3 animate-spin text-ai" aria-hidden="true" />
                            )}
                            <span>
                                {transcribing
                                    ? 'Transcribing…'
                                    : hasTranscript
                                      ? 'Run again'
                                      : 'Transcribe'}
                            </span>
                        </Button>
                    </div>
                )}

                {/* Diarized Mono Speaker Segments (`frame:nrjqlojx8t`) */}
                {segments.length > 0 ? (
                    <div
                        data-testid="transcript-segments-list"
                        className="max-h-[280px] space-y-1.5 overflow-y-auto rounded-md border border-border bg-surface p-2"
                    >
                        {segments.map((seg, idx) => {
                            const start = getSegmentStart(seg);
                            const end = getSegmentEnd(seg);
                            const active =
                                (playing || currentTime > 0) &&
                                currentTime >= start &&
                                currentTime <= Math.max(end, start + 0.5);
                            return (
                                <button
                                    key={`${idx}-${start}`}
                                    type="button"
                                    onClick={() => seekTo(start)}
                                    className={cn(
                                        'block w-full rounded-sm px-2.5 py-2 text-left transition-colors cursor-pointer',
                                        active ? 'bg-subtle' : 'hover:bg-subtle/60',
                                    )}
                                >
                                    <div className="flex items-center gap-2 text-[11.5px]">
                                        <span className="font-mono text-ink-muted tabular-nums">
                                            [{formatSecondsMmSs(start)}]
                                        </span>
                                        {seg.speaker && (
                                            <span className="font-semibold text-ink">
                                                {seg.speaker}
                                            </span>
                                        )}
                                    </div>
                                    <p className="mt-1 text-[12.5px] leading-relaxed text-ink-secondary">
                                        {seg.text}
                                    </p>
                                </button>
                            );
                        })}
                    </div>
                ) : transcriptText.trim() ? (
                    <div
                        data-testid="transcript-plain-text"
                        className="max-h-[260px] overflow-y-auto rounded-md border border-border bg-surface p-3 text-[12.5px] leading-relaxed text-ink-secondary whitespace-pre-wrap"
                    >
                        {transcriptText}
                    </div>
                ) : (
                    <p className="text-[12px] text-ink-muted">No transcript stored yet.</p>
                )}

                {/* Copy & Save to Metadata Actions (`frame:nrjqlojx8t`) */}
                {hasTranscript && (
                    <div className="space-y-2">
                        <div className="flex items-center gap-2">
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                data-testid="copy-transcript-btn"
                                onClick={() => void handleCopyTranscript()}
                                className="h-8 flex-1 gap-1.5 text-[12px]"
                            >
                                <Copy className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                                <span>Copy transcript</span>
                            </Button>

                            {canEdit && (
                                <Button
                                    type="button"
                                    size="sm"
                                    disabled={savingMeta}
                                    data-testid="save-transcript-meta-btn"
                                    onClick={() => void handleSaveToMetadata()}
                                    className="h-8 flex-1 gap-1.5 text-[12px]"
                                >
                                    {savingMeta ? (
                                        <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
                                    ) : (
                                        <Save className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                                    )}
                                    <span>{savingMeta ? 'Saving…' : 'Save to metadata'}</span>
                                </Button>
                            )}
                        </div>

                        {hasUnsavedTranscript && (
                            <p className="text-[11px] leading-snug text-ink-muted">
                                Not saved yet. Saving writes the transcript to{' '}
                                <code className="font-mono">{sidecarPath}</code>
                            </p>
                        )}
                    </div>
                )}
            </div>
        </div>
    );
}
