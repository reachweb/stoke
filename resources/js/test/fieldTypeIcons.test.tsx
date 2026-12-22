import { readFileSync } from 'node:fs';
import { render, screen } from '@testing-library/react';
import { Globe, Puzzle, Share2, Type } from 'lucide-react';
import { describe, expect, it, vi } from 'vitest';
import { FieldRenderer } from '@/components/fields/FieldRenderer';
import { TooltipProvider } from '@/components/ui/tooltip';
import {
    FIELD_TYPE_ICONS,
    FIELDSET_ICONS_BY_NAME,
    iconForFieldset,
    iconForFieldType,
} from '@/lib/fieldTypeIcon';
import type { FieldType } from '@/types/blueprint';

const FIELD_TYPES = Object.keys(FIELD_TYPE_ICONS) as FieldType[];

describe('fieldtype icons', () => {
    it('gives every fieldtype its own icon', () => {
        expect(FIELD_TYPES).toHaveLength(18);
        expect(new Set(Object.values(FIELD_TYPE_ICONS)).size).toBe(FIELD_TYPES.length);
    });

    it('falls back safely for unknown types and site-defined fieldsets', () => {
        expect(iconForFieldType('from_the_future')).toBe(Type);
        expect(iconForFieldType('constructor')).toBe(Type);
        expect(iconForFieldType(undefined)).toBe(Type);
        expect(iconForFieldset('seo')).not.toBe(Puzzle);
        expect(iconForFieldset('my_fieldset')).toBe(Puzzle);
    });

    it('uses the icon a site sets on its fieldset and ignores unknown names', () => {
        expect(iconForFieldset('social', 'share-2')).toBe(Share2);
        expect(iconForFieldset('seo', ' Globe ')).toBe(Globe);
        expect(iconForFieldset('seo', 'not-an-icon')).toBe(iconForFieldset('seo'));
        expect(iconForFieldset('social', 'constructor')).toBe(Puzzle);
    });

    it('documents every supported fieldset icon name', () => {
        const docs = readFileSync('docs/BLUEPRINT_REFERENCE.md', 'utf8');
        const line = docs.split('\n').find((l) => l.startsWith("`icon` sets the fieldset's icon"));
        for (const name of Object.keys(FIELDSET_ICONS_BY_NAME)) {
            expect(line).toContain(`\`${name}\``);
        }
    });

    it.each(FIELD_TYPES)('shows the %s icon beside the field label in entry forms', (type) => {
        const { container } = render(
            <TooltipProvider>
                <FieldRenderer
                    field={{ handle: 'sample', display: 'Sample field', type, config: {} }}
                    name="data.sample"
                    id="sample"
                    value={undefined}
                    onChange={vi.fn()}
                />
            </TooltipProvider>,
        );

        const icons = container.querySelectorAll(`[data-fieldtype-icon="${type}"]`);
        expect(icons).toHaveLength(1);
        expect(icons[0]).toHaveAttribute('aria-hidden', 'true');
        expect(screen.getAllByText('Sample field').length).toBeGreaterThan(0);
    });
});
