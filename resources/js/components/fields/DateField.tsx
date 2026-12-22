import * as React from 'react';
import { Calendar as CalendarIcon, ChevronLeft, ChevronRight, Clock, X } from 'lucide-react';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import { Button } from '@/components/ui/button';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { cn } from '@/lib/utils';

const WEEKDAYS = ['Su', 'Mo', 'Tu', 'We', 'Th', 'Fr', 'Sa'] as const;
const MONTHS = [
    'January',
    'February',
    'March',
    'April',
    'May',
    'June',
    'July',
    'August',
    'September',
    'October',
    'November',
    'December',
] as const;

function pad2(n: number): string {
    return String(n).padStart(2, '0');
}

function parseDateParts(raw: string | null | undefined): {
    year: number;
    month: number;
    day: number;
    time: string;
} | null {
    if (!raw || typeof raw !== 'string') return null;
    const trimmed = raw.trim();
    const dateMatch = trimmed.match(/^(\d{4})-(\d{2})-(\d{2})(?:[T ](\d{2}:\d{2}))?/);
    if (!dateMatch) return null;
    const year = Number.parseInt(dateMatch[1], 10);
    const month = Number.parseInt(dateMatch[2], 10) - 1;
    const day = Number.parseInt(dateMatch[3], 10);
    if (month < 0 || month > 11 || day < 1 || day > 31) return null;
    return {
        year,
        month,
        day,
        time: dateMatch[4] ?? '09:00',
    };
}

function formatDisplayDate(parts: { year: number; month: number; day: number; time: string }, timeEnabled: boolean): string {
    const shortMonth = MONTHS[parts.month]?.slice(0, 3) ?? '';
    if (timeEnabled) {
        return `${shortMonth} ${parts.day}, ${parts.year} · ${parts.time}`;
    }
    return `${shortMonth} ${parts.day}, ${parts.year}`;
}

function buildIsoOutput(year: number, month: number, day: number, time: string, timeEnabled: boolean): string {
    const dateStr = `${year}-${pad2(month + 1)}-${pad2(day)}`;
    if (!timeEnabled) return dateStr;
    const safeTime = /^\d{2}:\d{2}$/.test(time) ? time : '00:00';
    return `${dateStr}T${safeTime}:00Z`;
}

export interface DateFieldProps extends FieldComponentProps<string | null | undefined> {
    /** Compact mode for narrow 2-column inspector grids (hides external clear button; Clear stays inside popover). */
    compact?: boolean;
}

/**
 * `date` fieldtype component (`T4.7`): calendar popover + optional time input + UTC timezone indicator
 * (matching `Publish date` in `frame:dgj56fw6qs` & `frame:f5i469orqq`).
 */
export function DateField({
    field,
    name,
    id,
    value,
    onChange,
    onBlur,
    error,
    disabled,
    compact = false,
}: DateFieldProps) {
    const timeEnabled = Boolean(field.config?.time_enabled);
    const parsed = React.useMemo(() => parseDateParts(value), [value]);

    const today = React.useMemo(() => new Date(), []);
    const [open, setOpen] = React.useState(false);
    const [viewYear, setViewYear] = React.useState(parsed?.year ?? today.getUTCFullYear());
    const [viewMonth, setViewMonth] = React.useState(parsed?.month ?? today.getUTCMonth());
    const [timeStr, setTimeStr] = React.useState(parsed?.time ?? '09:00');

    React.useEffect(() => {
        if (parsed) {
            setViewYear(parsed.year);
            setViewMonth(parsed.month);
            setTimeStr(parsed.time);
        }
    }, [parsed]);

    const firstDayOfMonth = new Date(Date.UTC(viewYear, viewMonth, 1)).getUTCDay();
    const daysInMonth = new Date(Date.UTC(viewYear, viewMonth + 1, 0)).getUTCDate();

    const prevMonth = () => {
        if (viewMonth === 0) {
            setViewMonth(11);
            setViewYear((y) => y - 1);
        } else {
            setViewMonth((m) => m - 1);
        }
    };

    const nextMonth = () => {
        if (viewMonth === 11) {
            setViewMonth(0);
            setViewYear((y) => y + 1);
        } else {
            setViewMonth((m) => m + 1);
        }
    };

    const selectDay = (day: number) => {
        const nextIso = buildIsoOutput(viewYear, viewMonth, day, timeStr, timeEnabled);
        onChange(nextIso);
        if (!timeEnabled) {
            setOpen(false);
            onBlur?.();
        }
    };

    const handleTimeChange = (nextTime: string) => {
        setTimeStr(nextTime);
        if (parsed) {
            onChange(buildIsoOutput(parsed.year, parsed.month, parsed.day, nextTime, true));
        }
    };

    const cells: Array<number | null> = [];
    for (let i = 0; i < firstDayOfMonth; i += 1) cells.push(null);
    for (let d = 1; d <= daysInMonth; d += 1) cells.push(d);

    return (
        <FieldWrapper
            id={id}
            name={name}
            label={field.display}
            handle={compact ? undefined : field.handle}
            fieldType={field.type}
            required={field.required}
            instructions={field.instructions}
            error={error}
        >
            <div className="relative flex items-center gap-1.5">
                <Popover open={open} onOpenChange={setOpen}>
                    <PopoverTrigger asChild>
                        <button
                            id={id}
                            type="button"
                            disabled={disabled}
                            aria-invalid={Boolean(error)}
                            className={cn(
                                'flex h-[var(--input-height)] w-full items-center gap-2 rounded-sm border bg-surface text-left text-sm transition-colors cursor-pointer',
                                compact ? 'px-2.5 text-[13px]' : 'px-3',
                                'focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus',
                                'disabled:cursor-not-allowed disabled:opacity-50',
                                error
                                    ? 'border-danger ring-3 ring-danger/15'
                                    : 'border-border-strong hover:bg-subtle/40',
                                parsed ? 'text-ink' : 'text-ink-muted',
                            )}
                        >
                            <CalendarIcon
                                className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                            <span className="flex-1 truncate tabular-nums">
                                {parsed
                                    ? formatDisplayDate(parsed, timeEnabled)
                                    : timeEnabled
                                      ? 'Pick date & time…'
                                      : 'Pick a date…'}
                            </span>
                            {timeEnabled && parsed && (
                                <span className="shrink-0 rounded-[4px] border border-border bg-subtle px-1 font-mono text-[10px] text-ink-muted">
                                    UTC
                                </span>
                            )}
                        </button>
                    </PopoverTrigger>

                    <PopoverContent align="start" className="w-[272px] p-3">
                        <div className="mb-2.5 flex items-center justify-between">
                            <button
                                type="button"
                                onClick={prevMonth}
                                aria-label="Previous month"
                                className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-secondary hover:bg-subtle hover:text-ink cursor-pointer"
                            >
                                <ChevronLeft className="h-4 w-4" aria-hidden="true" />
                            </button>
                            <div className="text-[13px] font-semibold text-ink tabular-nums">
                                {MONTHS[viewMonth]} {viewYear}
                            </div>
                            <button
                                type="button"
                                onClick={nextMonth}
                                aria-label="Next month"
                                className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-secondary hover:bg-subtle hover:text-ink cursor-pointer"
                            >
                                <ChevronRight className="h-4 w-4" aria-hidden="true" />
                            </button>
                        </div>

                        <div className="grid grid-cols-7 gap-0.5 text-center text-[11px] font-medium text-ink-muted">
                            {WEEKDAYS.map((wd) => (
                                <div key={wd} className="py-1">
                                    {wd}
                                </div>
                            ))}
                        </div>

                        <div className="mt-1 grid grid-cols-7 gap-0.5" role="grid" aria-label="Calendar">
                            {cells.map((day, idx) => {
                                if (day === null) {
                                    return <div key={`empty-${idx}`} className="h-8" />;
                                }
                                const isSelected =
                                    parsed?.year === viewYear &&
                                    parsed?.month === viewMonth &&
                                    parsed?.day === day;
                                return (
                                    <button
                                        key={day}
                                        type="button"
                                        onClick={() => selectDay(day)}
                                        aria-pressed={isSelected}
                                        className={cn(
                                            'grid h-8 w-8 place-items-center rounded-sm text-xs tabular-nums transition-colors cursor-pointer',
                                            isSelected
                                                ? 'bg-signal font-semibold text-on-signal'
                                                : 'text-ink hover:bg-subtle',
                                        )}
                                    >
                                        {day}
                                    </button>
                                );
                            })}
                        </div>

                        {timeEnabled && (
                            <div className="mt-3 flex items-center gap-2 border-t border-border pt-2.5">
                                <Clock className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                <input
                                    type="time"
                                    aria-label="Time (UTC)"
                                    value={timeStr}
                                    onChange={(e) => handleTimeChange(e.target.value)}
                                    className="h-7 flex-1 rounded-sm border border-border-strong bg-surface px-2 font-mono text-xs text-ink tabular-nums"
                                />
                                <span className="font-mono text-[11px] text-ink-muted">UTC</span>
                            </div>
                        )}

                        <div className="mt-2.5 flex items-center justify-between border-t border-border pt-2">
                            <Button
                                type="button"
                                variant="ghost"
                                size="sm"
                                className="h-7 px-2 text-xs"
                                onClick={() => {
                                    const now = new Date();
                                    const y = now.getUTCFullYear();
                                    const m = now.getUTCMonth();
                                    const d = now.getUTCDate();
                                    setViewYear(y);
                                    setViewMonth(m);
                                    onChange(buildIsoOutput(y, m, d, timeStr, timeEnabled));
                                    if (!timeEnabled) setOpen(false);
                                }}
                            >
                                Today
                            </Button>
                            {!field.required && parsed && (
                                <Button
                                    type="button"
                                    variant="ghost"
                                    size="sm"
                                    className="h-7 px-2 text-xs text-ink-muted"
                                    onClick={() => {
                                        onChange(null);
                                        setOpen(false);
                                    }}
                                >
                                    Clear
                                </Button>
                            )}
                        </div>
                    </PopoverContent>
                </Popover>

                {!compact && !field.required && parsed && !disabled && (
                    <button
                        type="button"
                        onClick={() => onChange(null)}
                        aria-label={`Clear ${field.display}`}
                        className="inline-flex h-[var(--input-height)] w-8 shrink-0 items-center justify-center rounded-sm border border-border text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                    >
                        <X className="h-3.5 w-3.5" aria-hidden="true" />
                    </button>
                )}
            </div>
        </FieldWrapper>
    );
}
