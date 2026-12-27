import { createLucideIcon } from 'lucide-react';

/**
 * Stoke's AI / MCP marker: a quill whose barbs are two lines of text.
 *
 * Drawn on the Lucide 24px grid (outline, round caps and joins) so it takes the
 * same props as any Lucide icon (`className`, `strokeWidth`, `size`). Use it
 * wherever the CP marks agent or AI activity, in place of Lucide's `Sparkles`.
 * See "AI icon" in docs/brand-guidelines.md.
 */
export const AiIcon = createLucideIcon('feather-lines', [
    ['path', { d: 'M16 14C14 17.5 9.5 19.5 6 18C4 13 6.5 7 13 4.5C16 3.3 19.5 3 20 5C20.4 7 19.8 8.6 19 10', key: 'vane' }],
    ['path', { d: 'M19 10h-5', key: 'line-1' }],
    ['path', { d: 'M17.5 14H10', key: 'line-2' }],
    ['path', { d: 'M17 7 3 21', key: 'shaft' }],
]);
