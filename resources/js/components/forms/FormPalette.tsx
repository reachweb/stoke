import * as React from 'react';
import {
    AlignLeft,
    Calendar,
    CheckSquare,
    ChevronDownSquare,
    CircleDot,
    Clock,
    DollarSign,
    EyeOff,
    FolderKanban,
    Globe,
    Hash,
    Heading,
    Mail,
    Minus,
    Paperclip,
    Phone,
    Search,
    ShieldCheck,
    SlidersHorizontal,
    Star,
    Type,
} from 'lucide-react';
import { Input } from '@/components/ui/input';
import type { FormInlineFieldDto, PresentationFieldEntryDto } from '@/types/forms';

export interface PaletteTileDef {
    key: string;
    label: string;
    group: 'Text & contact' | 'Choice & survey' | 'Dates & numbers' | 'Upload & layout';
    icon: typeof Type;
    createEntry: (existingHandles: Set<string>) => FormInlineFieldDto | PresentationFieldEntryDto;
}

function uniqueHandle(base: string, existing: Set<string>): string {
    if (!existing.has(base)) return base;
    let i = 2;
    while (existing.has(`${base}_${i}`)) {
        i += 1;
    }
    return `${base}_${i}`;
}

export const FORM_PALETTE_TILES: readonly PaletteTileDef[] = [
    // Text & contact
    {
        key: 'short_text',
        label: 'Short Text',
        group: 'Text & contact',
        icon: Type,
        createEntry: (existing) => ({
            handle: uniqueHandle('text_field', existing),
            display: 'Short text',
            type: 'text',
            width: 100,
            required: false,
            config: { placeholder: '' },
        }),
    },
    {
        key: 'email',
        label: 'Email',
        group: 'Text & contact',
        icon: Mail,
        createEntry: (existing) => ({
            handle: uniqueHandle('email', existing),
            display: 'Email',
            type: 'text',
            width: 50,
            required: true,
            validate: [{ rule: 'email' }],
            config: { input_type: 'email', placeholder: 'you@example.com' },
        }),
    },
    {
        key: 'phone',
        label: 'Phone',
        group: 'Text & contact',
        icon: Phone,
        createEntry: (existing) => ({
            handle: uniqueHandle('phone', existing),
            display: 'Phone',
            type: 'text',
            width: 50,
            required: false,
            validate: [{ rule: 'phone' }],
            config: { input_type: 'tel', international: true, placeholder: '+1 555 0100' },
        }),
    },
    {
        key: 'website_url',
        label: 'Website URL',
        group: 'Text & contact',
        icon: Globe,
        createEntry: (existing) => ({
            handle: uniqueHandle('website', existing),
            display: 'Website',
            type: 'text',
            width: 100,
            required: false,
            validate: [{ rule: 'url' }],
            config: { input_type: 'url', placeholder: 'https://' },
        }),
    },
    {
        key: 'long_text',
        label: 'Long Text',
        group: 'Text & contact',
        icon: AlignLeft,
        createEntry: (existing) => ({
            handle: uniqueHandle('message', existing),
            display: 'Message',
            type: 'textarea',
            width: 100,
            required: false,
            config: { rows: 4, placeholder: 'Write your response…' },
        }),
    },
    {
        key: 'hidden',
        label: 'Hidden',
        group: 'Text & contact',
        icon: EyeOff,
        createEntry: (existing) => ({
            handle: uniqueHandle('source', existing),
            display: 'Hidden field',
            type: 'text',
            width: 100,
            required: false,
            config: { input_type: 'hidden' },
        }),
    },
    // Choice & survey
    {
        key: 'dropdown',
        label: 'Dropdown',
        group: 'Choice & survey',
        icon: ChevronDownSquare,
        createEntry: (existing) => ({
            handle: uniqueHandle('topic', existing),
            display: 'Select an option',
            type: 'select',
            width: 100,
            required: false,
            config: {
                display: 'dropdown',
                options: ['Option 1', 'Option 2', 'Option 3'],
            },
        }),
    },
    {
        key: 'radio',
        label: 'Radio',
        group: 'Choice & survey',
        icon: CircleDot,
        createEntry: (existing) => ({
            handle: uniqueHandle('choice', existing),
            display: 'Choice',
            type: 'select',
            width: 100,
            required: false,
            config: {
                display: 'radio',
                options: ['Option A', 'Option B', 'Option C'],
            },
        }),
    },
    {
        key: 'checkboxes',
        label: 'Checkboxes',
        group: 'Choice & survey',
        icon: CheckSquare,
        createEntry: (existing) => ({
            handle: uniqueHandle('interests', existing),
            display: 'Checkboxes',
            type: 'checkboxes',
            width: 100,
            required: false,
            config: {
                options: ['First option', 'Second option'],
            },
        }),
    },
    {
        key: 'rating',
        label: 'Star Rating',
        group: 'Choice & survey',
        icon: Star,
        createEntry: (existing) => ({
            handle: uniqueHandle('rating', existing),
            display: 'Rating',
            type: 'number',
            width: 100,
            required: false,
            config: { display: 'rating', min: 1, max: 5, integer: true },
        }),
    },
    {
        key: 'scale',
        label: 'Opinion Scale',
        group: 'Choice & survey',
        icon: SlidersHorizontal,
        createEntry: (existing) => ({
            handle: uniqueHandle('score', existing),
            display: 'How likely are you to recommend us?',
            type: 'number',
            width: 100,
            required: false,
            config: { display: 'scale', min: 1, max: 10, integer: true },
        }),
    },
    {
        key: 'consent',
        label: 'Consent',
        group: 'Choice & survey',
        icon: ShieldCheck,
        createEntry: (existing) => ({
            handle: uniqueHandle('consent', existing),
            display: 'Privacy consent',
            type: 'toggle',
            width: 100,
            required: true,
            validate: [{ rule: 'accepted' }],
            config: {
                display: 'consent',
                consent_markdown: 'I agree to the privacy policy.',
            },
        }),
    },
    // Dates & numbers
    {
        key: 'number',
        label: 'Number',
        group: 'Dates & numbers',
        icon: Hash,
        createEntry: (existing) => ({
            handle: uniqueHandle('quantity', existing),
            display: 'Number',
            type: 'number',
            width: 50,
            required: false,
            config: { integer: true, min: 0 },
        }),
    },
    {
        key: 'currency',
        label: 'Currency',
        group: 'Dates & numbers',
        icon: DollarSign,
        createEntry: (existing) => ({
            handle: uniqueHandle('budget', existing),
            display: 'Amount',
            type: 'number',
            width: 50,
            required: false,
            config: { display: 'currency', prefix: '$', step: 0.01, min: 0 },
        }),
    },
    {
        key: 'date',
        label: 'Date',
        group: 'Dates & numbers',
        icon: Calendar,
        createEntry: (existing) => ({
            handle: uniqueHandle('date', existing),
            display: 'Date',
            type: 'date',
            width: 50,
            required: false,
            config: { mode: 'single', time_enabled: false },
        }),
    },
    {
        key: 'time',
        label: 'Time',
        group: 'Dates & numbers',
        icon: Clock,
        createEntry: (existing) => ({
            handle: uniqueHandle('time', existing),
            display: 'Time',
            type: 'time',
            width: 50,
            required: false,
            config: { format: '24h', step_minutes: 15 },
        }),
    },
    // Upload & layout
    {
        key: 'file',
        label: 'File Upload',
        group: 'Upload & layout',
        icon: Paperclip,
        createEntry: (existing) => ({
            handle: uniqueHandle('attachment', existing),
            display: 'Attachment',
            type: 'file',
            width: 100,
            required: false,
            config: {
                max_files: 1,
                max_size_mb: 10,
                allowed_extensions: ['pdf', 'png', 'jpg'],
                storage_mode: 'private',
            },
        }),
    },
    {
        key: 'group',
        label: 'Group',
        group: 'Upload & layout',
        icon: FolderKanban,
        createEntry: (existing) => ({
            handle: uniqueHandle('details', existing),
            display: 'Details group',
            type: 'group',
            width: 100,
            required: false,
            config: {
                fields: [
                    {
                        handle: 'first_name',
                        display: 'First name',
                        type: 'text',
                        width: 50,
                        required: false,
                        config: {},
                    },
                    {
                        handle: 'last_name',
                        display: 'Last name',
                        type: 'text',
                        width: 50,
                        required: false,
                        config: {},
                    },
                ],
            },
        }),
    },
    {
        key: 'heading',
        label: 'Heading',
        group: 'Upload & layout',
        icon: Heading,
        createEntry: (existing) => ({
            presentation: 'heading',
            id: uniqueHandle('section_heading', existing),
            text: 'Section heading',
            level: 3,
            width: 100,
        }),
    },
    {
        key: 'divider',
        label: 'Divider',
        group: 'Upload & layout',
        icon: Minus,
        createEntry: (existing) => ({
            presentation: 'divider',
            id: uniqueHandle('divider', existing),
            width: 100,
        }),
    },
];

const PALETTE_GROUPS: ReadonlyArray<PaletteTileDef['group']> = [
    'Text & contact',
    'Choice & survey',
    'Dates & numbers',
    'Upload & layout',
];

export interface FormPaletteProps {
    onAddTile: (tile: PaletteTileDef) => void;
    disabled?: boolean;
}

/**
 * Left 236px searchable 2-column field palette matching Paraframe `F4` (light) & `F5` (dark).
 */
export function FormPalette({ onAddTile, disabled = false }: FormPaletteProps) {
    const [query, setQuery] = React.useState('');
    const inputRef = React.useRef<HTMLInputElement | null>(null);

    const needle = query.trim().toLowerCase();

    return (
        <aside
            aria-label="Field palette"
            className="flex w-[236px] shrink-0 flex-col border-r border-border bg-surface"
        >
            <div className="p-3 pb-2">
                <div className="relative">
                    <Search
                        className="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                        aria-hidden="true"
                    />
                    <Input
                        ref={inputRef}
                        value={query}
                        onChange={(e) => setQuery(e.target.value)}
                        placeholder="Search fields"
                        className="h-8 bg-subtle pr-7 pl-8 text-[12.5px]"
                    />
                    <span
                        className="pointer-events-none absolute top-1/2 right-2 -translate-y-1/2 rounded border border-border bg-surface px-1 font-mono text-[10px] text-ink-muted"
                        aria-hidden="true"
                    >
                        /
                    </span>
                </div>
            </div>

            <div className="flex-1 space-y-3.5 overflow-y-auto px-3 pb-4">
                {PALETTE_GROUPS.map((group) => {
                    const items = FORM_PALETTE_TILES.filter(
                        (tile) =>
                            tile.group === group &&
                            (!needle || tile.label.toLowerCase().includes(needle)),
                    );
                    if (items.length === 0) return null;
                    return (
                        <div key={group}>
                            <div className="mb-1.5 text-[11px] font-medium text-ink-muted">
                                {group}
                            </div>
                            <div className="grid grid-cols-2 gap-1.5">
                                {items.map((tile) => {
                                    const Icon = tile.icon;
                                    return (
                                        <button
                                            key={tile.key}
                                            type="button"
                                            disabled={disabled}
                                            onClick={() => onAddTile(tile)}
                                            className="flex items-center gap-1.5 rounded-md border border-border bg-surface px-2 py-1.5 text-left text-[12px] font-medium text-ink-secondary transition-colors hover:border-border-strong hover:bg-subtle hover:text-ink disabled:cursor-not-allowed disabled:opacity-50 dark:bg-subtle"
                                        >
                                            <Icon
                                                className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                            <span className="truncate">{tile.label}</span>
                                        </button>
                                    );
                                })}
                            </div>
                        </div>
                    );
                })}
            </div>
        </aside>
    );
}
