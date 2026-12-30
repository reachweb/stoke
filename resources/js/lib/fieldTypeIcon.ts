import {
    AlignLeft,
    BookOpen,
    Briefcase,
    Building2,
    Calendar,
    Clock,
    Code,
    CreditCard,
    FileCode,
    FileStack,
    FileText,
    Globe,
    Group,
    Hash,
    Heart,
    Image as ImageIcon,
    Info,
    Layers,
    LayoutGrid,
    LayoutTemplate,
    Link as LinkIcon,
    Link2,
    List,
    ListChecks,
    Lock,
    Mail,
    MapPin,
    Megaphone,
    MessageSquare,
    Palette,
    Paperclip,
    Phone,
    Pilcrow,
    Puzzle,
    Search,
    SearchCheck,
    Settings,
    Share2,
    ShieldCheck,
    ShoppingCart,
    Sparkles,
    Star,
    Tag,
    Tags,
    ToggleLeft,
    Type,
    User,
    Users,
    Video,
    type LucideIcon,
} from 'lucide-react';
import type { FieldType } from '@/types/blueprint';

/**
 * The one icon per fieldtype used everywhere in the Control Panel (Blueprint builder,
 * entry forms, diffs, click-to-edit pills), following Paraframe `frame:sjkdrretbj`.
 * `Record<FieldType, …>` makes `npm run typecheck` fail when a new fieldtype has no icon.
 */
export const FIELD_TYPE_ICONS: Record<FieldType, LucideIcon> = {
    text: Type,
    textarea: AlignLeft,
    slug: Link2,
    aesop: Pilcrow,
    markdown: FileCode,
    code: Code,
    replicator: Layers,
    group: Group,
    asset: ImageIcon,
    entries: FileStack,
    terms: Tags,
    link: LinkIcon,
    select: List,
    checkboxes: ListChecks,
    toggle: ToggleLeft,
    number: Hash,
    date: Calendar,
    time: Clock,
    file: Paperclip,
    color: Palette,
};

/** Icons for fieldsets that ship with Stoke, keyed by handle. */
const FIELDSET_ICONS: Record<string, LucideIcon> = {
    seo: SearchCheck,
};

/**
 * Lucide names a site may set as `icon:` in `fieldsets/*.yaml`. Curated so the bundle does not
 * carry the whole Lucide set; keep the list in `docs/BLUEPRINT_REFERENCE.md` in step.
 */
export const FIELDSET_ICONS_BY_NAME: Record<string, LucideIcon> = {
    'book-open': BookOpen,
    briefcase: Briefcase,
    'building-2': Building2,
    calendar: Calendar,
    clock: Clock,
    code: Code,
    'credit-card': CreditCard,
    'file-text': FileText,
    globe: Globe,
    heart: Heart,
    image: ImageIcon,
    info: Info,
    'layout-grid': LayoutGrid,
    'layout-template': LayoutTemplate,
    link: LinkIcon,
    lock: Lock,
    mail: Mail,
    'map-pin': MapPin,
    megaphone: Megaphone,
    'message-square': MessageSquare,
    palette: Palette,
    phone: Phone,
    search: Search,
    'search-check': SearchCheck,
    settings: Settings,
    'share-2': Share2,
    'shield-check': ShieldCheck,
    'shopping-cart': ShoppingCart,
    sparkles: Sparkles,
    star: Star,
    tag: Tag,
    user: User,
    users: Users,
    video: Video,
};

/** Icon for a fieldtype; unknown types (e.g. from an older revision) fall back to plain text. */
export function iconForFieldType(type: string | null | undefined): LucideIcon {
    const key = type?.toLowerCase() ?? '';
    return Object.hasOwn(FIELD_TYPE_ICONS, key) ? FIELD_TYPE_ICONS[key as FieldType] : Type;
}

/** Icon for a reusable fieldset: its YAML `icon`, then Stoke's built-ins, then a puzzle piece. */
export function iconForFieldset(handle: string, icon?: string | null): LucideIcon {
    const name = icon?.trim().toLowerCase() ?? '';
    if (Object.hasOwn(FIELDSET_ICONS_BY_NAME, name)) return FIELDSET_ICONS_BY_NAME[name];
    return Object.hasOwn(FIELDSET_ICONS, handle) ? FIELDSET_ICONS[handle] : Puzzle;
}
