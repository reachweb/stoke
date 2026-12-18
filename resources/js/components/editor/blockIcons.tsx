import {
    BarChart3,
    Code2,
    Hash,
    Image as ImageIcon,
    LayoutGrid,
    LayoutTemplate,
    Mail,
    Megaphone,
    MessageSquareWarning,
    Quote,
    Sparkles,
    SquareStack,
    type LucideIcon,
} from 'lucide-react';
import type { ResolvedBlockDef, ResolvedFieldDef } from '@/types/blueprint';

const ICON_BY_KEY: Record<string, LucideIcon> = {
    callout: MessageSquareWarning,
    warning: MessageSquareWarning,
    alert: MessageSquareWarning,
    'message-square': MessageSquareWarning,
    hero: LayoutTemplate,
    'layout-template': LayoutTemplate,
    feature_grid: LayoutGrid,
    features: LayoutGrid,
    grid: LayoutGrid,
    'layout-grid': LayoutGrid,
    quote: Quote,
    testimonial: Quote,
    metric_grid: Hash,
    metrics: BarChart3,
    stats: Hash,
    hash: Hash,
    cta_banner: Megaphone,
    cta: Megaphone,
    banner: Megaphone,
    megaphone: Megaphone,
    newsletter_signup: Mail,
    newsletter: Mail,
    mail: Mail,
    code_snippet: Code2,
    code: Code2,
    gallery: ImageIcon,
    image: ImageIcon,
    sparkles: Sparkles,
};

/**
 * Resolves a crisp Lucide icon for a reusable Stoke block schema (used across
 * `SlashCommandMenu`, `AesopSetNodeView`, and `ReplicatorBuilder`).
 */
export function iconForBlock(block: Pick<ResolvedBlockDef, 'handle' | 'icon'>): LucideIcon {
    const iconKey = block.icon?.trim().toLowerCase();
    if (iconKey && ICON_BY_KEY[iconKey]) {
        return ICON_BY_KEY[iconKey];
    }
    const handleKey = block.handle.trim().toLowerCase();
    if (ICON_BY_KEY[handleKey]) {
        return ICON_BY_KEY[handleKey];
    }
    for (const [pattern, icon] of Object.entries(ICON_BY_KEY)) {
        if (handleKey.includes(pattern)) {
            return icon;
        }
    }
    return SquareStack;
}

/**
 * Builds deterministic initial default field values for a newly inserted Aesop inline set
 * or Replicator block, honoring Blueprint field `defaultValue` metadata.
 */
export function buildBlockDefaultValues(fields: readonly ResolvedFieldDef[]): Record<string, unknown> {
    const out: Record<string, unknown> = {};
    for (const field of fields) {
        if (field.defaultValue !== undefined) {
            out[field.handle] =
                typeof structuredClone === 'function'
                    ? structuredClone(field.defaultValue)
                    : field.defaultValue;
            continue;
        }
        switch (field.type) {
            case 'toggle':
                out[field.handle] = false;
                break;
            case 'checkboxes':
            case 'aesop':
            case 'replicator':
                out[field.handle] = [];
                break;
            case 'select':
            case 'entries':
            case 'terms':
            case 'asset':
                out[field.handle] = field.isMultiple ? [] : null;
                break;
            case 'group':
                out[field.handle] = buildBlockDefaultValues(field.fields ?? []);
                break;
            case 'text':
            case 'textarea':
            case 'markdown':
            case 'code':
                out[field.handle] = '';
                break;
            default:
                out[field.handle] = null;
                break;
        }
    }
    return out;
}

/**
 * Extracts a concise single-line summary for collapsed `Replicator` / `Aesop` block cards
 * (matching Paraframe `frame:xlnvbstl6m`: e.g. `"3 features · Flat files in Git..."` or
 * `"“The quietest tool on my dock.” · Ingrid Haugen"`).
 */
export function extractBlockSummary(
    block: ResolvedBlockDef | undefined,
    values: Record<string, unknown>,
): string {
    const parts: string[] = [];
    const orderedKeys = block
        ? block.fields.map((f) => f.handle)
        : Object.keys(values).filter((k) => k !== 'id' && k !== 'type' && k !== 'enabled');

    for (const key of orderedKeys) {
        if (parts.length >= 2) break;
        const val = values[key];
        if (typeof val === 'string') {
            const clean = val.trim().replace(/\s+/g, ' ');
            if (clean) {
                parts.push(clean.length > 68 ? `${clean.slice(0, 68)}…` : clean);
            }
        } else if (Array.isArray(val) && val.length > 0) {
            const fieldDef = block?.fields.find((f) => f.handle === key);
            const noun = (fieldDef?.display ?? key).toLowerCase();
            parts.push(`${val.length} ${noun}`);
        }
    }

    return parts.join(' · ');
}
