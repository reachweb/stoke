import * as React from 'react';
import { Head, Link, router, usePage } from '@inertiajs/react';
import {
    Blocks,
    ChevronRight,
    FileCode2,
    Globe2,
    Layers,
    LayoutTemplate,
    Plus,
    Puzzle,
    Search,
    Tags,
} from 'lucide-react';
import { toast } from 'sonner';
import { FieldsetIcon } from '@/components/fields/FieldTypeIcon';
import { Button } from '@/components/ui/button';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type { SharedPageProps } from '@/types/inertia';
import type { BlueprintsIndexPayload } from '@/types/schemaBuilder';

type BlueprintsIndexPageProps = SharedPageProps & BlueprintsIndexPayload;

function slugifyHandle(input: string): string {
    return input
        .toLowerCase()
        .trim()
        .replace(/[^a-z0-9]+/g, '_')
        .replace(/^_+|_+$/g, '')
        .slice(0, 64);
}

function categoryIcon(category: string) {
    switch (category) {
        case 'collection':
            return Layers;
        case 'taxonomy':
            return Tags;
        case 'global':
            return Globe2;
        default:
            return LayoutTemplate;
    }
}

/**
 * Blueprints, Fieldsets & Global Blocks Index (`T4.11`, Paraframe `frame:5xi7t3ggne`).
 */
export default function BlueprintsIndexPage() {
    const props = usePage<BlueprintsIndexPageProps>().props;
    const [search, setSearch] = React.useState(props.filters.q ?? '');
    const [activeKind, setActiveKind] = React.useState<string>(props.filters.kind || 'all');

    // `+ New Blueprint` / Fieldset / Block creation dialog (`480px`, no blur)
    const [createOpen, setCreateOpen] = React.useState(false);
    const [newKind, setNewKind] = React.useState<'blueprint' | 'fieldset' | 'block'>('blueprint');
    const [newNamespace, setNewNamespace] = React.useState<string>(
        props.namespaces[0]?.value ?? 'globals',
    );
    const [newTitle, setNewTitle] = React.useState('');
    const [newHandle, setNewHandle] = React.useState('');
    const [handleTouched, setHandleTouched] = React.useState(false);
    const [newDescription, setNewDescription] = React.useState('');
    const [creating, setCreating] = React.useState(false);
    const [createError, setCreateError] = React.useState<string | null>(null);

    const openCreateModal = (kind: 'blueprint' | 'fieldset' | 'block' = 'blueprint') => {
        setNewKind(kind);
        setNewNamespace(props.namespaces[0]?.value ?? 'globals');
        setNewTitle('');
        setNewHandle('');
        setHandleTouched(false);
        setNewDescription('');
        setCreateError(null);
        setCreateOpen(true);
    };

    const qLower = search.trim().toLowerCase();

    const filteredBlueprints = React.useMemo(() => {
        return props.blueprints.filter((bp) => {
            if (activeKind === 'fieldsets' || activeKind === 'blocks') return false;
            if (activeKind === 'collections' && bp.category !== 'collection') return false;
            if (activeKind === 'taxonomies' && bp.category !== 'taxonomy') return false;
            if (activeKind === 'globals' && bp.category !== 'global') return false;
            if (!qLower) return true;
            return (
                bp.title.toLowerCase().includes(qLower) ||
                bp.handle.toLowerCase().includes(qLower) ||
                bp.namespace.toLowerCase().includes(qLower) ||
                bp.groupLabel.toLowerCase().includes(qLower)
            );
        });
    }, [activeKind, props.blueprints, qLower]);

    const filteredFieldsets = React.useMemo(() => {
        if (
            activeKind !== 'all' &&
            activeKind !== 'fieldsets'
        ) {
            return [];
        }
        return props.fieldsets.filter((fs) => {
            if (!qLower) return true;
            return (
                fs.title.toLowerCase().includes(qLower) ||
                fs.handle.toLowerCase().includes(qLower) ||
                (fs.description ?? '').toLowerCase().includes(qLower)
            );
        });
    }, [activeKind, props.fieldsets, qLower]);

    const filteredBlocks = React.useMemo(() => {
        if (activeKind !== 'all' && activeKind !== 'blocks') {
            return [];
        }
        return props.blocks.filter((blk) => {
            if (!qLower) return true;
            return (
                blk.title.toLowerCase().includes(qLower) ||
                blk.handle.toLowerCase().includes(qLower) ||
                (blk.description ?? '').toLowerCase().includes(qLower)
            );
        });
    }, [activeKind, props.blocks, qLower]);

    const handleCreateSubmit = async (e: React.FormEvent) => {
        e.preventDefault();
        if (creating) return;
        const handle = newHandle.trim() || slugifyHandle(newTitle);
        if (!newTitle.trim() || !handle) {
            setCreateError('Enter both a title and a snake_case handle.');
            return;
        }
        setCreating(true);
        setCreateError(null);
        try {
            const resp = await cpFetch(props.createUrl, {
                method: 'POST',
                credentials: 'same-origin',
                headers: buildJsonHeaders(),
                body: JSON.stringify({
                    kind: newKind,
                    namespace: newKind === 'blueprint' ? newNamespace : undefined,
                    handle,
                    title: newTitle.trim(),
                    description: newDescription.trim() || undefined,
                }),
            });
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                editUrl?: string;
                message?: string;
            };
            if (!resp.ok || !body.editUrl) {
                setCreateError(body.message || `Could not create schema (${resp.status}).`);
                return;
            }
            toast.success(body.message || `Created "${newTitle.trim()}".`);
            setCreateOpen(false);
            router.visit(body.editUrl);
        } catch {
            setCreateError('Network error while creating schema.');
        } finally {
            setCreating(false);
        }
    };

    const showBlueprintsTable =
        activeKind === 'all' ||
        activeKind === 'collections' ||
        activeKind === 'taxonomies' ||
        activeKind === 'globals';
    const showReusableParts =
        activeKind === 'all' || activeKind === 'fieldsets' || activeKind === 'blocks';

    return (
        <>
            <Head title="Blueprints" />

            <StudioLayout
                activeSection="blueprints"
                breadcrumbs={[{ label: 'Blueprints' }]}
                topBarActions={
                    <Button
                        type="button"
                        size="sm"
                        onClick={() => openCreateModal('blueprint')}
                        className="h-8 gap-1.5 text-[12.5px]"
                    >
                        <Plus className="h-3.5 w-3.5" strokeWidth={2} />
                        <span>New Blueprint</span>
                    </Button>
                }
            >
                <div className="mx-auto max-w-[1160px] space-y-6 px-6 py-7">
                    {/* Header */}
                    <div className="flex flex-wrap items-end justify-between gap-4">
                        <div className="space-y-1">
                            <h1 className="text-[24px] font-semibold tracking-[-0.02em] text-ink">
                                Blueprints
                            </h1>
                            <p className="text-[13.5px] text-ink-secondary">
                                Visual schema definitions compiled to deterministic YAML 1.2 and
                                Draft 2020-12 JSON Schema.
                            </p>
                        </div>
                        <div className="flex items-center gap-3 text-[12px] tabular-nums text-ink-muted">
                            <span>
                                <strong className="font-semibold text-ink">
                                    {props.counts.blueprints}
                                </strong>{' '}
                                blueprints
                            </span>
                            <span>·</span>
                            <span>
                                <strong className="font-semibold text-ink">
                                    {props.counts.fieldsets}
                                </strong>{' '}
                                fieldsets
                            </span>
                            <span>·</span>
                            <span>
                                <strong className="font-semibold text-ink">
                                    {props.counts.blocks}
                                </strong>{' '}
                                blocks
                            </span>
                        </div>
                    </div>

                    {/* Search & Kind Filter Pills */}
                    <div className="flex flex-wrap items-center gap-2.5">
                        <div className="relative min-w-[220px] flex-1 max-w-sm">
                            <Search
                                className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                strokeWidth={1.75}
                            />
                            <Input
                                value={search}
                                onChange={(e) => setSearch(e.target.value)}
                                placeholder="Search blueprints, fieldsets, or blocks…"
                                aria-label="Search blueprints"
                                className="h-8 pl-8 text-[12.5px]"
                            />
                        </div>

                        <div className="flex flex-wrap items-center gap-1">
                            {[
                                { key: 'all', label: 'All' },
                                { key: 'collections', label: 'Collections' },
                                { key: 'taxonomies', label: 'Taxonomies' },
                                { key: 'globals', label: 'Globals' },
                                { key: 'fieldsets', label: 'Fieldsets' },
                                { key: 'blocks', label: 'Blocks' },
                            ].map((pill) => {
                                const active = activeKind === pill.key;
                                return (
                                    <button
                                        key={pill.key}
                                        type="button"
                                        onClick={() => setActiveKind(pill.key)}
                                        aria-pressed={active}
                                        className={cn(
                                            'h-8 rounded-sm border px-2.5 text-[12px] font-medium transition-colors cursor-pointer',
                                            active
                                                ? 'border-border-accent-soft bg-accent-soft text-ink font-medium'
                                                : 'border-border bg-surface text-ink-secondary hover:bg-subtle hover:text-ink',
                                        )}
                                    >
                                        {pill.label}
                                    </button>
                                );
                            })}
                        </div>
                    </div>

                    {/* Content Blueprints Table */}
                    {showBlueprintsTable && (
                        <section className="space-y-2.5">
                            <div className="flex items-center justify-between">
                                <h2 className="text-[11.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                    Content Blueprints
                                </h2>
                                <span className="text-[12px] tabular-nums text-ink-muted">
                                    {filteredBlueprints.length}{' '}
                                    {filteredBlueprints.length === 1 ? 'schema' : 'schemas'}
                                </span>
                            </div>

                            {filteredBlueprints.length === 0 ? (
                                <div className="rounded-lg border border-dashed border-border bg-surface px-6 py-10 text-center">
                                    <p className="text-[13px] font-medium text-ink">
                                        No matching blueprints
                                    </p>
                                    <p className="mt-1 text-[12px] text-ink-muted">
                                        Create a new blueprint or adjust your filter selection.
                                    </p>
                                </div>
                            ) : (
                                <div className="overflow-hidden rounded-lg border border-border bg-surface">
                                    <table className="w-full border-collapse text-left text-[13px]">
                                        <thead>
                                            <tr className="border-b border-border bg-subtle/50 text-[11px] font-semibold uppercase tracking-[0.05em] text-ink-muted">
                                                <th className="px-4 py-2.5">Blueprint</th>
                                                <th className="px-4 py-2.5">Scope</th>
                                                <th className="px-4 py-2.5">Schema</th>
                                                <th className="px-4 py-2.5">Usage</th>
                                                <th className="px-4 py-2.5 text-right">YAML File</th>
                                            </tr>
                                        </thead>
                                        <tbody className="divide-y divide-border">
                                            {filteredBlueprints.map((bp) => {
                                                const Icon = categoryIcon(bp.category);
                                                return (
                                                    <tr
                                                        key={bp.key}
                                                        className="group transition-colors hover:bg-subtle/50"
                                                    >
                                                        <td className="px-4 py-3">
                                                            <Link
                                                                href={bp.editUrl}
                                                                className="flex items-center gap-3"
                                                            >
                                                                <span className="grid h-8 w-8 shrink-0 place-items-center rounded-md border border-border bg-subtle text-ink-secondary group-hover:border-border-strong group-hover:text-ink">
                                                                    <Icon
                                                                        className="h-4 w-4"
                                                                        strokeWidth={1.75}
                                                                    />
                                                                </span>
                                                                <div className="min-w-0">
                                                                    <div className="font-semibold text-ink underline-offset-2 group-hover:underline group-hover:decoration-signal-strong transition-colors">
                                                                        {bp.title}
                                                                    </div>
                                                                    <div className="font-mono text-[11.5px] text-ink-muted">
                                                                        {bp.handle}
                                                                    </div>
                                                                </div>
                                                            </Link>
                                                        </td>
                                                        <td className="px-4 py-3">
                                                            <span className="inline-flex items-center rounded-sm border border-border bg-subtle/60 px-2 py-0.5 text-[11.5px] font-medium text-ink-secondary">
                                                                {bp.groupLabel}
                                                            </span>
                                                        </td>
                                                        <td className="px-4 py-3 text-[12.5px] tabular-nums text-ink-secondary">
                                                            <span>
                                                                {bp.fieldCount}{' '}
                                                                {bp.fieldCount === 1
                                                                    ? 'field'
                                                                    : 'fields'}
                                                            </span>
                                                            <span className="mx-1.5 text-border-strong">
                                                                ·
                                                            </span>
                                                            <span className="text-ink-muted">
                                                                {bp.sectionCount}{' '}
                                                                {bp.sectionCount === 1
                                                                    ? 'section'
                                                                    : 'sections'}
                                                            </span>
                                                            {bp.importCount > 0 && (
                                                                <span className="ml-2 inline-flex items-center rounded-xs bg-subtle px-1.5 py-0.5 font-mono text-[10.5px] text-ink-muted">
                                                                    +{bp.importCount} import
                                                                    {bp.importCount === 1 ? '' : 's'}
                                                                </span>
                                                            )}
                                                        </td>
                                                        <td className="px-4 py-3 text-[12.5px] tabular-nums text-ink-secondary">
                                                            {bp.entryCount}{' '}
                                                            {bp.category === 'global'
                                                                ? bp.entryCount === 1
                                                                    ? 'set'
                                                                    : 'sets'
                                                                : bp.category === 'taxonomy'
                                                                  ? bp.entryCount === 1
                                                                      ? 'term'
                                                                      : 'terms'
                                                                  : bp.entryCount === 1
                                                                    ? 'entry'
                                                                    : 'entries'}
                                                        </td>
                                                        <td className="px-4 py-3 text-right">
                                                            <Link
                                                                href={bp.editUrl}
                                                                className="inline-flex items-center gap-1.5 font-mono text-[11.5px] text-ink-muted hover:text-ink"
                                                            >
                                                                <span className="hidden sm:inline">
                                                                    {bp.sourcePath}
                                                                </span>
                                                                <ChevronRight className="h-3.5 w-3.5" />
                                                            </Link>
                                                        </td>
                                                    </tr>
                                                );
                                            })}
                                        </tbody>
                                    </table>
                                </div>
                            )}
                        </section>
                    )}

                    {/* Reusable Parts: Fieldsets & Global Blocks */}
                    {showReusableParts && (
                        <section className="grid gap-6 lg:grid-cols-2">
                            {/* Fieldsets */}
                            {(activeKind === 'all' || activeKind === 'fieldsets') && (
                                <div className="space-y-2.5">
                                    <div className="flex items-center justify-between">
                                        <h2 className="flex items-center gap-1.5 text-[11.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                            <Puzzle className="h-3.5 w-3.5" strokeWidth={1.75} />
                                            <span>Reusable Fieldsets</span>
                                        </h2>
                                        <Button
                                            type="button"
                                            variant="ghost"
                                            size="sm"
                                            onClick={() => openCreateModal('fieldset')}
                                            className="h-7 gap-1 px-2 text-[11.5px]"
                                        >
                                            <Plus className="h-3 w-3" />
                                            <span>New Fieldset</span>
                                        </Button>
                                    </div>

                                    <div className="divide-y divide-border overflow-hidden rounded-lg border border-border bg-surface">
                                        {filteredFieldsets.length === 0 ? (
                                            <div className="px-4 py-8 text-center text-[12.5px] text-ink-muted">
                                                No reusable fieldsets yet. Create one to share fields
                                                via <code className="font-mono">import:</code>.
                                            </div>
                                        ) : (
                                            filteredFieldsets.map((fs) => (
                                                <Link
                                                    key={fs.key}
                                                    href={fs.editUrl}
                                                    className="flex items-center justify-between gap-3 px-4 py-3 transition-colors hover:bg-subtle/60"
                                                >
                                                    <FieldsetIcon
                                                        handle={fs.handle}
                                                        icon={fs.icon}
                                                        className="h-4 w-4 text-ink-secondary"
                                                    />
                                                    <div className="min-w-0 flex-1">
                                                        <div className="flex items-center gap-2">
                                                            <span className="font-semibold text-[13px] text-ink">
                                                                {fs.title}
                                                            </span>
                                                            <code className="rounded-xs bg-subtle px-1.5 py-0.5 font-mono text-[11px] text-ink-muted">
                                                                import: {fs.handle}
                                                            </code>
                                                        </div>
                                                        <div className="mt-0.5 text-[12px] text-ink-muted">
                                                            {fs.fieldCount}{' '}
                                                            {fs.fieldCount === 1
                                                                ? 'field'
                                                                : 'fields'}{' '}
                                                            · Imported by {fs.usedByCount}{' '}
                                                            {fs.usedByCount === 1
                                                                ? 'schema'
                                                                : 'schemas'}
                                                        </div>
                                                    </div>
                                                    <ChevronRight className="h-4 w-4 shrink-0 text-ink-muted" />
                                                </Link>
                                            ))
                                        )}
                                    </div>
                                </div>
                            )}

                            {/* Global Blocks */}
                            {(activeKind === 'all' || activeKind === 'blocks') && (
                                <div className="space-y-2.5">
                                    <div className="flex items-center justify-between">
                                        <h2 className="flex items-center gap-1.5 text-[11.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                            <Blocks className="h-3.5 w-3.5" strokeWidth={1.75} />
                                            <span>Global Blocks</span>
                                        </h2>
                                        <Button
                                            type="button"
                                            variant="ghost"
                                            size="sm"
                                            onClick={() => openCreateModal('block')}
                                            className="h-7 gap-1 px-2 text-[11.5px]"
                                        >
                                            <Plus className="h-3 w-3" />
                                            <span>New Block</span>
                                        </Button>
                                    </div>

                                    <div className="divide-y divide-border overflow-hidden rounded-lg border border-border bg-surface">
                                        {filteredBlocks.length === 0 ? (
                                            <div className="px-4 py-8 text-center text-[12.5px] text-ink-muted">
                                                No global blocks yet. Create blocks for Replicator
                                                and Aesop inline sets.
                                            </div>
                                        ) : (
                                            filteredBlocks.map((blk) => (
                                                <Link
                                                    key={blk.key}
                                                    href={blk.editUrl}
                                                    className="flex items-center justify-between gap-3 px-4 py-3 transition-colors hover:bg-subtle/60"
                                                >
                                                    <div className="min-w-0">
                                                        <div className="flex items-center gap-2">
                                                            <span className="font-semibold text-[13px] text-ink">
                                                                {blk.title}
                                                            </span>
                                                            <code className="rounded-xs bg-subtle px-1.5 py-0.5 font-mono text-[11px] text-ink-muted">
                                                                {blk.handle}
                                                            </code>
                                                        </div>
                                                        <div className="mt-0.5 text-[12px] text-ink-muted">
                                                            {blk.fieldCount}{' '}
                                                            {blk.fieldCount === 1
                                                                ? 'field'
                                                                : 'fields'}{' '}
                                                            · Used in {blk.usedByCount}{' '}
                                                            {blk.usedByCount === 1
                                                                ? 'blueprint'
                                                                : 'blueprints'}
                                                        </div>
                                                    </div>
                                                    <ChevronRight className="h-4 w-4 shrink-0 text-ink-muted" />
                                                </Link>
                                            ))
                                        )}
                                    </div>
                                </div>
                            )}
                        </section>
                    )}
                </div>

                {/* New Blueprint / Fieldset / Block Dialog (`480px`, no blur) */}
                <Dialog open={createOpen} onOpenChange={setCreateOpen}>
                    <DialogContent className="max-w-[480px]">
                        <form onSubmit={handleCreateSubmit}>
                            <DialogHeader>
                                <DialogTitle className="flex items-center gap-2">
                                    <FileCode2 className="h-4 w-4 text-ink-secondary" />
                                    <span>
                                        {newKind === 'fieldset'
                                            ? 'New Fieldset'
                                            : newKind === 'block'
                                              ? 'New Global Block'
                                              : 'New Blueprint'}
                                    </span>
                                </DialogTitle>
                                <DialogDescription>
                                    Creates a clean YAML 1.2 schema file and opens it in the visual
                                    builder.
                                </DialogDescription>
                            </DialogHeader>

                            <div className="space-y-4 py-4">
                                <div className="grid grid-cols-3 gap-1.5 rounded-md border border-border bg-subtle/60 p-1">
                                    {(
                                        [
                                            { key: 'blueprint', label: 'Blueprint' },
                                            { key: 'fieldset', label: 'Fieldset' },
                                            { key: 'block', label: 'Global Block' },
                                        ] as const
                                    ).map((opt) => (
                                        <button
                                            key={opt.key}
                                            type="button"
                                            onClick={() => setNewKind(opt.key)}
                                            className={cn(
                                                'rounded-xs py-1.5 text-[12px] font-medium transition-colors cursor-pointer',
                                                newKind === opt.key
                                                    ? 'bg-surface text-ink shadow-xs'
                                                    : 'text-ink-muted hover:text-ink',
                                            )}
                                        >
                                            {opt.label}
                                        </button>
                                    ))}
                                </div>

                                {newKind === 'blueprint' && (
                                    <div className="space-y-1.5">
                                        <Label htmlFor="new-bp-namespace">Namespace</Label>
                                        <select
                                            id="new-bp-namespace"
                                            value={newNamespace}
                                            onChange={(e) => setNewNamespace(e.target.value)}
                                            className="flex h-9 w-full rounded-md border border-border bg-surface px-3 text-[13px] text-ink focus:border-border-focus focus:outline-none"
                                        >
                                            {props.namespaces.map((ns) => (
                                                <option key={ns.value} value={ns.value}>
                                                    {ns.label} ({ns.value})
                                                </option>
                                            ))}
                                        </select>
                                    </div>
                                )}

                                <div className="space-y-1.5">
                                    <Label htmlFor="new-bp-title">Title</Label>
                                    <Input
                                        id="new-bp-title"
                                        value={newTitle}
                                        onChange={(e) => {
                                            const v = e.target.value;
                                            setNewTitle(v);
                                            if (!handleTouched) {
                                                setNewHandle(slugifyHandle(v));
                                            }
                                        }}
                                        placeholder={
                                            newKind === 'fieldset'
                                                ? 'e.g. Social Metadata'
                                                : newKind === 'block'
                                                  ? 'e.g. Testimonial Quote'
                                                  : 'e.g. Essay'
                                        }
                                        autoFocus
                                    />
                                </div>

                                <div className="space-y-1.5">
                                    <Label htmlFor="new-bp-handle">Handle</Label>
                                    <Input
                                        id="new-bp-handle"
                                        value={newHandle}
                                        onChange={(e) => {
                                            setHandleTouched(true);
                                            setNewHandle(e.target.value.toLowerCase());
                                        }}
                                        placeholder="snake_case_handle"
                                        className="font-mono text-[12.5px]"
                                    />
                                    <p className="font-mono text-[11px] text-ink-muted">
                                        {newKind === 'fieldset'
                                            ? `fieldsets/${newHandle || 'handle'}.yaml`
                                            : newKind === 'block'
                                              ? `blocks/${newHandle || 'handle'}.yaml`
                                              : `blueprints/${newNamespace}/${newHandle || 'handle'}.yaml`}
                                    </p>
                                </div>

                                <div className="space-y-1.5">
                                    <Label htmlFor="new-bp-desc">Description (optional)</Label>
                                    <Input
                                        id="new-bp-desc"
                                        value={newDescription}
                                        onChange={(e) => setNewDescription(e.target.value)}
                                        placeholder="Short guidance for editors and MCP agents…"
                                    />
                                </div>

                                {createError && (
                                    <p className="text-xs font-medium text-danger">{createError}</p>
                                )}
                            </div>

                            <DialogFooter>
                                <Button
                                    type="button"
                                    variant="outline"
                                    disabled={creating}
                                    onClick={() => setCreateOpen(false)}
                                >
                                    Cancel
                                </Button>
                                <Button type="submit" disabled={creating}>
                                    {creating ? 'Creating…' : 'Create & open builder'}
                                </Button>
                            </DialogFooter>
                        </form>
                    </DialogContent>
                </Dialog>
            </StudioLayout>
        </>
    );
}
