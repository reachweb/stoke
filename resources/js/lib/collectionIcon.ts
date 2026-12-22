import {
    BookOpen,
    FileText,
    Files,
    Home,
    Mail,
    ScrollText,
    Users,
    type LucideIcon,
} from 'lucide-react';

/** Icon for a collection: its Blueprint icon, then well-known handles, then a plain document. */
export function collectionIcon(
    handle: string,
    options: { blueprintIcon?: string | null; structured?: boolean } = {},
): LucideIcon {
    const icon = options.blueprintIcon?.toLowerCase().trim() ?? '';
    const key = handle.toLowerCase();

    if (icon === 'book-open' || key === 'docs' || key === 'documentation') return BookOpen;
    if (icon === 'users' || key === 'authors' || key === 'people' || key === 'team') return Users;
    if (icon === 'scroll-text' || key === 'changelog' || key === 'releases') return ScrollText;
    if (icon === 'mail' || key === 'newsletters' || key === 'newsletter') return Mail;
    if (icon === 'home' || key === 'home') return Home;
    if (icon === 'files' || key === 'pages' || options.structured) return Files;
    return FileText;
}
