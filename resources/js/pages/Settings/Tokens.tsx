import * as React from 'react';
import { Head, Link, router, usePage } from '@inertiajs/react';
import {
    AlertCircle,
    AlertTriangle,
    Ban,
    Calendar,
    Check,
    Copy,
    Globe2,
    Image as ImageIcon,
    Info,
    KeyRound,
    Loader2,
    Lock,
    MoreHorizontal,
    Palette,
    Plus,
    ShieldCheck,
    Terminal,
    Trash2,
    Users,
    Webhook,
    Wrench,
} from 'lucide-react';
import { toast } from 'sonner';
import {
    AlertDialog,
    AlertDialogCancel,
    AlertDialogContent,
    AlertDialogDescription,
    AlertDialogFooter,
    AlertDialogHeader,
    AlertDialogTitle,
} from '@/components/ui/alert-dialog';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Input } from '@/components/ui/input';
import { Kbd } from '@/components/ui/kbd';
import { Label } from '@/components/ui/label';
import { Switch } from '@/components/ui/switch';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { normalizeValidationErrors } from '@/lib/precognition';
import { cn } from '@/lib/utils';
import type { SharedPageProps } from '@/types/inertia';

export interface McpTokenRowDto {
    id: number;
    name: string;
    tokenPrefix: string;
    scopes: string[];
    draftOnly: boolean;
    rateLimitRpm: number;
    lastUsedAt: string | null;
    lastUsedLabel: string;
    expiresAt: string | null;
    expiresLabel: string;
    revokedAt: string | null;
    status: 'active' | 'expired' | 'revoked';
    createdAt: string;
    revokeUrl: string;
}

export interface McpClientSnippetsDto {
    claudeCode: string;
    cursor: string;
    curl: string;
    stdio: string;
}

export interface SettingsTokensPayload {
    tokens: McpTokenRowDto[];
    activeCount: number;
    revokedCount: number;
    draftOnlyPolicy: boolean;
    mcpEndpointUrl: string;
    mcpHttpPath: string;
    defaultRateLimitRpm: number;
    snippets: McpClientSnippetsDto;
    createUrl: string;
    policyUrl: string;
    settingsUrl: string;
}

type TokensPageProps = SharedPageProps & SettingsTokensPayload;
type ExpiryPreset = '30' | '90' | '365' | 'never' | 'custom';
type SnippetTab = 'claudeCode' | 'cursor' | 'curl' | 'stdio';

interface CreatedTokenRevealState {
    plaintext: string;
    record: McpTokenRowDto;
    snippets: McpClientSnippetsDto;
}

const SCOPE_OPTIONS: ReadonlyArray<{
    id: string;
    description: string;
    isPublish?: boolean;
}> = [
    { id: 'mcp:read', description: 'Read content, drafts, blueprints and assets' },
    { id: 'mcp:schema', description: 'Create and change collections, taxonomies, blueprints and templates' },
    { id: 'mcp:write', description: 'Create, edit and delete entries, terms, globals and navigation' },
    {
        id: 'mcp:publish',
        description: 'Publish without review; also needed to change terms or delete taxonomies',
        isPublish: true,
    },
];

const SETTINGS_NAV_GROUPS: ReadonlyArray<{
    label: string;
    items: ReadonlyArray<{
        key: string;
        label: string;
        icon: React.ComponentType<{ className?: string; strokeWidth?: number }>;
    }>;
}> = [
    {
        label: 'Studio',
        items: [
            { key: 'general', label: 'General', icon: Palette },
            { key: 'sites', label: 'Sites', icon: Globe2 },
            { key: 'users', label: 'Users & roles', icon: Users },
            { key: 'presets', label: 'Image presets', icon: ImageIcon },
        ],
    },
    {
        label: 'Developers',
        items: [
            { key: 'mcp', label: 'MCP tokens', icon: KeyRound },
            { key: 'webhooks', label: 'Webhooks', icon: Webhook },
        ],
    },
    {
        label: 'System',
        items: [{ key: 'maintenance', label: 'Maintenance', icon: Wrench }],
    },
];

function computeFutureDateLabel(preset: ExpiryPreset, customDate: string): string {
    if (preset === 'never') return 'No expiration';
    if (preset === 'custom') {
        if (!customDate) return 'Choose a future date';
        const parsed = new Date(`${customDate}T12:00:00Z`);
        if (Number.isNaN(parsed.getTime())) return 'Choose a future date';
        return `Until ${parsed.toLocaleDateString('en-US', {
            month: 'short',
            day: 'numeric',
            year: 'numeric',
            timeZone: 'UTC',
        })}`;
    }
    const days = Number(preset);
    const target = new Date(Date.now() + days * 24 * 60 * 60 * 1000);
    return `Until ${target.toLocaleDateString('en-US', {
        month: 'short',
        day: 'numeric',
        year: 'numeric',
        timeZone: 'UTC',
    })}`;
}

async function copyTextToClipboard(text: string): Promise<boolean> {
    if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
        try {
            await navigator.clipboard.writeText(text);
            return true;
        } catch {
            // Fall through to legacy textarea copy.
        }
    }
    if (typeof document !== 'undefined') {
        const area = document.createElement('textarea');
        area.value = text;
        area.style.position = 'fixed';
        area.style.opacity = '0';
        document.body.appendChild(area);
        area.select();
        try {
            const ok = document.execCommand('copy');
            document.body.removeChild(area);
            return ok;
        } catch {
            document.body.removeChild(area);
        }
    }
    return false;
}

/**
 * Control Panel MCP Personal Access Token Manager & Agent Policy (`T5.7`).
 *
 * Implements Paraframe `frame:g9a0kmamko` (token list + live Draft-only switch),
 * `frame:2k6d5bpipq` (Create token modal), `frame:0ng9zwo0tn` (one-time Token created reveal),
 * and a 480px `AlertDialog` confirmation for revoking tokens.
 */
export default function SettingsTokensPage() {
    const props = usePage<TokensPageProps>().props;
    const {
        tokens,
        activeCount,
        revokedCount,
        mcpEndpointUrl,
        defaultRateLimitRpm,
        snippets,
        createUrl,
        policyUrl,
        settingsUrl,
    } = props;
    const brandName = props.brand?.name || 'Stoke';

    const [draftOnlyPolicy, setDraftOnlyPolicy] = React.useState(props.draftOnlyPolicy);
    const [savingPolicy, setSavingPolicy] = React.useState(false);

    // Create token modal state (`frame:2k6d5bpipq`)
    const [createOpen, setCreateOpen] = React.useState(false);
    const [tokenName, setTokenName] = React.useState('');
    const [selectedScopes, setSelectedScopes] = React.useState<string[]>(['mcp:read', 'mcp:write']);
    const [tokenDraftOnly, setTokenDraftOnly] = React.useState(true);
    const [expiryPreset, setExpiryPreset] = React.useState<ExpiryPreset>('90');
    const [customExpiryDate, setCustomExpiryDate] = React.useState('');
    const [rateLimitRpm, setRateLimitRpm] = React.useState(String(defaultRateLimitRpm || 60));
    const [creating, setCreating] = React.useState(false);
    const [createError, setCreateError] = React.useState<string | null>(null);

    // One-time Token created modal state (`frame:0ng9zwo0tn`)
    const [revealState, setRevealState] = React.useState<CreatedTokenRevealState | null>(null);
    const [revealSnippetTab, setRevealSnippetTab] = React.useState<SnippetTab>('claudeCode');
    const [copiedToken, setCopiedToken] = React.useState(false);
    const [copiedSnippet, setCopiedSnippet] = React.useState(false);

    // Reference client config snippet switcher below table
    const [guideTab, setGuideTab] = React.useState<'stdio' | 'http'>('stdio');
    const [copiedGuide, setCopiedGuide] = React.useState(false);

    // Revoke 480px AlertDialog state
    const [revokeTarget, setRevokeTarget] = React.useState<McpTokenRowDto | null>(null);
    const [revoking, setRevoking] = React.useState(false);

    React.useEffect(() => {
        setDraftOnlyPolicy(props.draftOnlyPolicy);
    }, [props.draftOnlyPolicy]);

    const resetCreateForm = () => {
        setTokenName('');
        setSelectedScopes(['mcp:read', 'mcp:write']);
        setTokenDraftOnly(true);
        setExpiryPreset('90');
        setCustomExpiryDate('');
        setRateLimitRpm(String(defaultRateLimitRpm || 60));
        setCreateError(null);
    };

    const toggleScope = (scopeId: string) => {
        setCreateError(null);
        setSelectedScopes((prev) =>
            prev.includes(scopeId) ? prev.filter((s) => s !== scopeId) : [...prev, scopeId],
        );
    };

    const handleTogglePolicy = async (nextValue: boolean) => {
        if (savingPolicy) return;
        setSavingPolicy(true);
        const previous = draftOnlyPolicy;
        setDraftOnlyPolicy(nextValue);

        try {
            const resp = await cpFetch(policyUrl, {
                method: 'PUT',
                credentials: 'same-origin',
                headers: buildJsonHeaders(),
                body: JSON.stringify({ draftOnlyPolicy: nextValue }),
            });
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                draftOnlyPolicy?: boolean;
                message?: string;
            };
            if (!resp.ok || !body.ok) {
                setDraftOnlyPolicy(previous);
                toast.error(body.message || `Failed to update agent policy (${resp.status}).`);
                return;
            }
            setDraftOnlyPolicy(Boolean(body.draftOnlyPolicy));
            toast.success(body.message || 'Updated Draft-only agent policy.');
            router.reload({ only: ['draftOnlyPolicy'] });
        } catch {
            setDraftOnlyPolicy(previous);
            toast.error('Network error while updating agent policy.');
        } finally {
            setSavingPolicy(false);
        }
    };

    const handleCreateToken = async (event: React.FormEvent) => {
        event.preventDefault();
        if (creating) return;

        const trimmedName = tokenName.trim();
        if (!trimmedName) {
            setCreateError('Enter a descriptive token name.');
            return;
        }
        if (selectedScopes.length === 0) {
            setCreateError('Select at least one MCP scope.');
            return;
        }
        if (expiryPreset === 'custom' && !customExpiryDate) {
            setCreateError('Pick an expiration date or choose a preset.');
            return;
        }

        const parsedRpm = Number.parseInt(rateLimitRpm, 10);
        if (!Number.isFinite(parsedRpm) || parsedRpm < 1 || parsedRpm > 10000) {
            setCreateError('Rate limit must be between 1 and 10,000 requests per minute.');
            return;
        }

        setCreating(true);
        setCreateError(null);

        const payload: Record<string, unknown> = {
            name: trimmedName,
            scopes: selectedScopes,
            draftOnly: draftOnlyPolicy ? true : tokenDraftOnly,
            rateLimitRpm: parsedRpm,
        };
        if (expiryPreset === 'custom') {
            payload.expiresAt = customExpiryDate;
        } else if (expiryPreset !== 'never') {
            payload.expiresInDays = Number(expiryPreset);
        }

        try {
            const resp = await cpFetch(createUrl, {
                method: 'POST',
                credentials: 'same-origin',
                headers: buildJsonHeaders(),
                body: JSON.stringify(payload),
            });
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                token?: string;
                record?: McpTokenRowDto;
                snippets?: McpClientSnippetsDto;
                message?: string;
                errors?: Record<string, unknown>;
            };
            if (!resp.ok || !body.ok || !body.token || !body.record || !body.snippets) {
                const flatErrors = normalizeValidationErrors(body.errors);
                const msg =
                    body.message ||
                    Object.values(flatErrors)[0] ||
                    `Could not create token (HTTP ${resp.status}).`;
                setCreateError(msg);
                toast.error(msg);
                return;
            }

            setCreateOpen(false);
            resetCreateForm();
            setCopiedToken(false);
            setCopiedSnippet(false);
            setRevealSnippetTab('claudeCode');
            setRevealState({
                plaintext: body.token,
                record: body.record,
                snippets: body.snippets,
            });
            toast.success(`Created MCP token "${body.record.name}".`);
            router.reload({ only: ['tokens', 'activeCount', 'revokedCount'] });
        } catch {
            setCreateError('Network error while creating token.');
            toast.error('Network error while creating token.');
        } finally {
            setCreating(false);
        }
    };

    const handleCloseReveal = () => {
        // Explicitly purge plaintext token from client memory on dialog dismissal.
        setRevealState(null);
        setCopiedToken(false);
        setCopiedSnippet(false);
    };

    const handleRevokeConfirm = async () => {
        if (!revokeTarget || revoking) return;
        setRevoking(true);
        try {
            const resp = await cpFetch(revokeTarget.revokeUrl, {
                method: 'DELETE',
                credentials: 'same-origin',
                headers: buildJsonHeaders(),
            });
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
            };
            if (!resp.ok || !body.ok) {
                toast.error(body.message || `Failed to revoke token (${resp.status}).`);
                return;
            }
            toast.success(body.message || `Revoked "${revokeTarget.name}".`);
            setRevokeTarget(null);
            router.reload({ only: ['tokens', 'activeCount', 'revokedCount'] });
        } catch {
            toast.error('Network error while revoking token.');
        } finally {
            setRevoking(false);
        }
    };

    const activeRevealSnippet = revealState ? revealState.snippets[revealSnippetTab] : '';

    return (
        <>
            <Head title="Settings · MCP tokens" />

            <StudioLayout
                activeSection="settings"
                noMainScroll
                contentClassName="p-0"
                breadcrumbs={[
                    { label: 'Settings', href: settingsUrl },
                    { label: 'MCP tokens' },
                ]}
            >
                <div className="flex h-[calc(100vh-52px)] w-full overflow-hidden">
                    {/* Shared Grouped Secondary Left Rail (matches `Settings/Index.tsx` & `frame:g9a0kmamko`) */}
                    <aside className="hidden w-[228px] shrink-0 flex-col gap-5 overflow-y-auto border-r border-border bg-canvas/50 p-4 md:flex">
                        {SETTINGS_NAV_GROUPS.map((group) => (
                            <div key={group.label} className="space-y-1">
                                <div className="px-2.5 text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                    {group.label}
                                </div>
                                <div className="space-y-0.5">
                                    {group.items.map((item) => {
                                        const Icon = item.icon;
                                        const active = item.key === 'mcp';
                                        const href = active
                                            ? '#'
                                            : `${settingsUrl}?tab=${item.key}`;
                                        return active ? (
                                            <span
                                                key={item.key}
                                                aria-current="page"
                                                className="flex w-full items-center gap-2.5 rounded-sm bg-subtle px-2.5 py-1.5 text-left text-[13px] font-medium text-ink"
                                            >
                                                <Icon
                                                    className="h-3.5 w-3.5 shrink-0 text-signal-strong"
                                                    strokeWidth={1.75}
                                                />
                                                <span className="truncate">{item.label}</span>
                                            </span>
                                        ) : (
                                            <Link
                                                key={item.key}
                                                href={href}
                                                className="flex w-full items-center gap-2.5 rounded-sm px-2.5 py-1.5 text-left text-[13px] text-ink-secondary transition-colors hover:bg-subtle hover:text-ink"
                                            >
                                                <Icon
                                                    className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                                    strokeWidth={1.75}
                                                />
                                                <span className="truncate">{item.label}</span>
                                            </Link>
                                        );
                                    })}
                                </div>
                            </div>
                        ))}
                    </aside>

                    {/* Main Tokens Workspace */}
                    <div className="flex-1 min-w-0 overflow-y-auto bg-canvas">
                        <div className="mx-auto max-w-[920px] space-y-6 px-6 py-7">
                            {/* Mobile Settings Back Link */}
                            <div className="flex flex-wrap gap-1.5 md:hidden">
                                {SETTINGS_NAV_GROUPS.flatMap((g) => g.items).map((item) =>
                                    item.key === 'mcp' ? (
                                        <span
                                            key={item.key}
                                            className="rounded-sm border border-border-accent-soft bg-accent-soft px-2.5 py-1 text-[12px] font-medium text-ink"
                                        >
                                            {item.label}
                                        </span>
                                    ) : (
                                        <Link
                                            key={item.key}
                                            href={`${settingsUrl}?tab=${item.key}`}
                                            className="rounded-sm border border-border bg-surface px-2.5 py-1 text-[12px] font-medium text-ink-secondary"
                                        >
                                            {item.label}
                                        </Link>
                                    ),
                                )}
                            </div>

                            {/* Page Header (`frame:g9a0kmamko`) */}
                            <header className="flex flex-wrap items-start justify-between gap-4">
                                <div className="space-y-1">
                                    <h1 className="text-[24px] font-semibold tracking-[-0.02em] text-ink leading-tight">
                                        MCP tokens
                                    </h1>
                                    <p className="text-[13px] text-ink-secondary">
                                        Let AI agents and scripts read and write {brandName} over
                                        MCP.
                                    </p>
                                </div>

                                <Button
                                    type="button"
                                    size="sm"
                                    onClick={() => {
                                        resetCreateForm();
                                        setCreateOpen(true);
                                    }}
                                    data-testid="btn-open-create-token"
                                    className="h-9 gap-1.5 px-3.5 text-[13px]"
                                >
                                    <Plus className="h-4 w-4" strokeWidth={2} />
                                    <span>Create token</span>
                                </Button>
                            </header>

                            {/* Agent Policy Section (`frame:g9a0kmamko`) */}
                            <section
                                className="grid gap-4 border-t border-border pt-6 md:grid-cols-[200px_minmax(0,1fr)] md:items-center"
                                aria-label="Agent policy"
                            >
                                <div className="space-y-1">
                                    <h2 className="text-[13.5px] font-semibold text-ink">
                                        Agent policy
                                    </h2>
                                    <p className="text-[12.5px] leading-relaxed text-ink-muted">
                                        Applies to every token. Changes take effect immediately.
                                    </p>
                                </div>

                                <div className="flex items-center justify-between gap-4 rounded-xl border border-border bg-surface px-4 py-3.5">
                                    <div className="flex items-start gap-3">
                                        <span className="mt-0.5 grid h-8 w-8 shrink-0 place-items-center rounded-md border border-ai-border bg-ai-soft text-ai">
                                            <ShieldCheck className="h-4 w-4" strokeWidth={1.75} />
                                        </span>
                                        <div className="space-y-0.5">
                                            <div className="text-[13.5px] font-semibold text-ink">
                                                Draft-only agent policy
                                            </div>
                                            <p className="text-[12.5px] text-ink-secondary">
                                                Agents can&apos;t publish; their published writes
                                                are held in review.
                                            </p>
                                        </div>
                                    </div>

                                    <div className="flex shrink-0 items-center gap-2.5">
                                        <span className="text-[12.5px] font-medium text-ink-secondary">
                                            {draftOnlyPolicy ? 'On' : 'Off'}
                                        </span>
                                        <Switch
                                            checked={draftOnlyPolicy}
                                            disabled={savingPolicy}
                                            aria-label="Toggle draft-only agent policy"
                                            data-testid="switch-draft-only-policy"
                                            onCheckedChange={(checked) =>
                                                void handleTogglePolicy(checked)
                                            }
                                        />
                                    </div>
                                </div>
                            </section>

                            {/* Tokens List Table (`frame:g9a0kmamko`) */}
                            <section className="space-y-3 border-t border-border pt-6">
                                <div className="flex flex-wrap items-end justify-between gap-2">
                                    <div className="space-y-0.5">
                                        <h2 className="text-[13.5px] font-semibold text-ink">
                                            Tokens
                                        </h2>
                                        <p className="text-[12.5px] text-ink-muted">
                                            Each token is shown once when it&apos;s created.
                                            Revoking one cuts off its agent at once.
                                        </p>
                                    </div>
                                    <span className="text-[12px] text-ink-muted tabular-nums">
                                        {activeCount} active · {revokedCount} revoked
                                    </span>
                                </div>

                                <div className="overflow-hidden rounded-xl border border-border bg-surface">
                                    {tokens.length === 0 ? (
                                        <div
                                            className="flex flex-col items-center justify-center px-6 py-12 text-center"
                                            data-testid="tokens-empty-state"
                                        >
                                            <span className="grid h-10 w-10 place-items-center rounded-full bg-subtle text-ink-muted">
                                                <KeyRound className="h-5 w-5" strokeWidth={1.75} />
                                            </span>
                                            <h3 className="mt-3 text-[14.5px] font-semibold text-ink">
                                                No MCP tokens yet
                                            </h3>
                                            <p className="mt-1 max-w-sm text-[12.5px] text-ink-secondary">
                                                Mint a scoped Personal Access Token to connect
                                                Claude Code, Cursor, or CI agents over Streamable
                                                HTTP.
                                            </p>
                                        </div>
                                    ) : (
                                        <div className="overflow-x-auto">
                                            <table
                                                className="w-full border-collapse text-left text-[13px]"
                                                data-testid="tokens-table"
                                            >
                                                <thead>
                                                    <tr className="border-b border-border bg-subtle/40 text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                                        <th className="px-4 py-2.5">Name</th>
                                                        <th className="px-4 py-2.5">Scopes</th>
                                                        <th className="px-4 py-2.5">Last used</th>
                                                        <th className="px-4 py-2.5">Expires</th>
                                                        <th className="px-4 py-2.5 text-right">
                                                            Rate limit
                                                        </th>
                                                        <th className="w-10 px-2 py-2.5" />
                                                    </tr>
                                                </thead>
                                                <tbody className="divide-y divide-border-row">
                                                    {tokens.map((tok) => {
                                                        const isRevoked = tok.status === 'revoked';
                                                        const isExpired = tok.status === 'expired';
                                                        return (
                                                            <tr
                                                                key={tok.id}
                                                                className={cn(
                                                                    'transition-colors',
                                                                    isRevoked
                                                                        ? 'opacity-65'
                                                                        : 'hover:bg-subtle/30',
                                                                )}
                                                            >
                                                                <td className="px-4 py-3 align-top">
                                                                    <div
                                                                        className={cn(
                                                                            'font-mono text-[13px] font-medium text-ink',
                                                                            isRevoked &&
                                                                                'line-through text-ink-muted',
                                                                        )}
                                                                    >
                                                                        {tok.name}
                                                                    </div>
                                                                    <div className="mt-0.5 flex flex-wrap items-center gap-1.5">
                                                                        <code className="font-mono text-[11.5px] text-ink-muted">
                                                                            {tok.tokenPrefix}…
                                                                        </code>
                                                                        {tok.draftOnly &&
                                                                            !isRevoked && (
                                                                                <span className="rounded-xs border border-ai-border bg-ai-soft px-1.5 py-0.2 text-[10px] font-medium text-ai">
                                                                                    Draft-only
                                                                                </span>
                                                                            )}
                                                                    </div>
                                                                </td>
                                                                <td className="px-4 py-3 align-top">
                                                                    <div className="flex flex-wrap gap-1.5">
                                                                        {tok.scopes.map((scope) => {
                                                                            const isPublish =
                                                                                scope ===
                                                                                'mcp:publish';
                                                                            return (
                                                                                <code
                                                                                    key={scope}
                                                                                    className={cn(
                                                                                        'rounded-xs border px-1.5 py-0.5 font-mono text-[11px]',
                                                                                        isPublish &&
                                                                                            !isRevoked
                                                                                            ? 'border-ai-border bg-ai-soft text-ai'
                                                                                            : 'border-border bg-subtle/70 text-ink-secondary',
                                                                                    )}
                                                                                >
                                                                                    {scope}
                                                                                </code>
                                                                            );
                                                                        })}
                                                                    </div>
                                                                </td>
                                                                <td className="px-4 py-3 align-top font-mono text-[12px] text-ink-secondary tabular-nums whitespace-nowrap">
                                                                    {tok.lastUsedLabel}
                                                                </td>
                                                                <td className="px-4 py-3 align-top whitespace-nowrap">
                                                                    {isRevoked ? (
                                                                        <span className="inline-flex items-center gap-1 text-[12px] text-ink-muted">
                                                                            <Ban className="h-3.5 w-3.5" />
                                                                            <span>Revoked</span>
                                                                        </span>
                                                                    ) : (
                                                                        <span
                                                                            className={cn(
                                                                                'font-mono text-[12px] tabular-nums',
                                                                                isExpired
                                                                                    ? 'text-danger'
                                                                                    : 'text-ink-secondary',
                                                                            )}
                                                                        >
                                                                            {tok.expiresLabel}
                                                                            {isExpired
                                                                                ? ' (expired)'
                                                                                : ''}
                                                                        </span>
                                                                    )}
                                                                </td>
                                                                <td className="px-4 py-3 align-top text-right font-mono text-[12px] text-ink-secondary tabular-nums whitespace-nowrap">
                                                                    {isRevoked
                                                                        ? '—'
                                                                        : `${tok.rateLimitRpm}/min`}
                                                                </td>
                                                                <td className="px-2 py-2.5 align-top text-right">
                                                                    {!isRevoked && (
                                                                        <DropdownMenu>
                                                                            <DropdownMenuTrigger
                                                                                asChild
                                                                            >
                                                                                <button
                                                                                    type="button"
                                                                                    aria-label={`Actions for ${tok.name}`}
                                                                                    data-testid={`token-actions-${tok.id}`}
                                                                                    className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted hover:bg-subtle hover:text-ink cursor-pointer"
                                                                                >
                                                                                    <MoreHorizontal className="h-4 w-4" />
                                                                                </button>
                                                                            </DropdownMenuTrigger>
                                                                            <DropdownMenuContent align="end">
                                                                                <DropdownMenuItem
                                                                                    className="text-danger focus:bg-danger-soft focus:text-danger"
                                                                                    onSelect={() =>
                                                                                        setRevokeTarget(
                                                                                            tok,
                                                                                        )
                                                                                    }
                                                                                >
                                                                                    <Trash2 className="mr-2 h-3.5 w-3.5" />
                                                                                    <span>
                                                                                        Revoke token
                                                                                    </span>
                                                                                </DropdownMenuItem>
                                                                            </DropdownMenuContent>
                                                                        </DropdownMenu>
                                                                    )}
                                                                </td>
                                                            </tr>
                                                        );
                                                    })}
                                                </tbody>
                                            </table>
                                        </div>
                                    )}
                                </div>
                            </section>

                            {/* Copyable `.mcp.json` & Streamable HTTP Connection Snippets */}
                            <section className="space-y-3 border-t border-border pt-6">
                                <div className="flex flex-wrap items-center justify-between gap-2">
                                    <div className="space-y-0.5">
                                        <h2 className="text-[13.5px] font-semibold text-ink">
                                            Client configuration
                                        </h2>
                                        <p className="text-[12.5px] text-ink-muted">
                                            Connect locally over <code className="font-mono">stdio</code>{' '}
                                            or remotely via Streamable HTTP at{' '}
                                            <code className="font-mono text-ink-secondary">
                                                {mcpEndpointUrl}
                                            </code>
                                            .
                                        </p>
                                    </div>

                                    <div className="inline-flex items-center rounded-md border border-border bg-subtle p-0.5 text-[12px]">
                                        <button
                                            type="button"
                                            onClick={() => {
                                                setGuideTab('stdio');
                                                setCopiedGuide(false);
                                            }}
                                            className={cn(
                                                'inline-flex items-center gap-1.5 rounded-[4px] px-2.5 py-1 font-medium cursor-pointer',
                                                guideTab === 'stdio'
                                                    ? 'bg-surface text-ink shadow-xs'
                                                    : 'text-ink-muted hover:text-ink',
                                            )}
                                        >
                                            <Terminal className="h-3.5 w-3.5" />
                                            <span>Local stdio (.mcp.json)</span>
                                        </button>
                                        <button
                                            type="button"
                                            onClick={() => {
                                                setGuideTab('http');
                                                setCopiedGuide(false);
                                            }}
                                            className={cn(
                                                'inline-flex items-center gap-1.5 rounded-[4px] px-2.5 py-1 font-medium cursor-pointer',
                                                guideTab === 'http'
                                                    ? 'bg-surface text-ink shadow-xs'
                                                    : 'text-ink-muted hover:text-ink',
                                            )}
                                        >
                                            <Globe2 className="h-3.5 w-3.5" />
                                            <span>Streamable HTTP</span>
                                        </button>
                                    </div>
                                </div>

                                <div className="relative rounded-xl border border-border bg-surface p-4">
                                    <Button
                                        type="button"
                                        variant="outline"
                                        size="sm"
                                        className="absolute right-3 top-3 h-7 gap-1.5 px-2.5 text-[11.5px]"
                                        onClick={async () => {
                                            const text =
                                                guideTab === 'stdio'
                                                    ? snippets.stdio
                                                    : snippets.claudeCode;
                                            if (await copyTextToClipboard(text)) {
                                                setCopiedGuide(true);
                                                toast.success('Copied MCP client snippet.');
                                                setTimeout(() => setCopiedGuide(false), 2000);
                                            }
                                        }}
                                    >
                                        {copiedGuide ? (
                                            <Check className="h-3.5 w-3.5 text-published" />
                                        ) : (
                                            <Copy className="h-3.5 w-3.5" />
                                        )}
                                        <span>{copiedGuide ? 'Copied' : 'Copy'}</span>
                                    </Button>
                                    <pre className="overflow-x-auto pr-20 font-mono text-[12px] leading-relaxed text-ink-secondary">
                                        {guideTab === 'stdio'
                                            ? snippets.stdio
                                            : snippets.claudeCode}
                                    </pre>
                                </div>
                            </section>
                        </div>
                    </div>
                </div>
            </StudioLayout>

            {/* Create Token Modal (`frame:2k6d5bpipq`) */}
            <Dialog
                open={createOpen}
                onOpenChange={(open) => {
                    if (!creating) {
                        setCreateOpen(open);
                    }
                }}
            >
                <DialogContent className="max-w-[640px] gap-5 p-6">
                    <DialogHeader>
                        <div className="flex items-center gap-3">
                            <span className="grid h-8 w-8 shrink-0 place-items-center rounded-md border border-ai-border bg-ai-soft text-ai">
                                <KeyRound className="h-4 w-4" strokeWidth={1.75} />
                            </span>
                            <div>
                                <DialogTitle className="text-[16px]">Create token</DialogTitle>
                                <DialogDescription className="sr-only">
                                    Create a scoped MCP Personal Access Token for Streamable HTTP.
                                </DialogDescription>
                            </div>
                        </div>
                    </DialogHeader>

                    <form onSubmit={(e) => void handleCreateToken(e)} className="space-y-4">
                        {/* Token Name */}
                        <div className="space-y-1.5">
                            <Label htmlFor="mcp-token-name" className="text-[12.5px] font-semibold">
                                Name
                            </Label>
                            <Input
                                id="mcp-token-name"
                                value={tokenName}
                                disabled={creating}
                                onChange={(e) => {
                                    setCreateError(null);
                                    setTokenName(e.target.value);
                                }}
                                placeholder="release-notes-bot"
                                className="font-mono text-[13px]"
                                autoFocus
                            />
                            <p className="text-[12px] text-ink-muted">
                                Shown beside everything this agent does.
                            </p>
                        </div>

                        {/* Scopes */}
                        <div className="space-y-1.5">
                            <Label className="text-[12.5px] font-semibold">Scopes</Label>
                            <div className="divide-y divide-border-row overflow-hidden rounded-lg border border-border bg-surface">
                                {SCOPE_OPTIONS.map((scope) => {
                                    const checked = selectedScopes.includes(scope.id);
                                    return (
                                        <label
                                            key={scope.id}
                                            className="flex cursor-pointer items-start gap-3 px-3.5 py-2.5 transition-colors hover:bg-subtle/40"
                                        >
                                            <Checkbox
                                                checked={checked}
                                                disabled={creating}
                                                aria-label={scope.id}
                                                className="mt-0.5"
                                                onCheckedChange={() => toggleScope(scope.id)}
                                            />
                                            <div className="grid flex-1 gap-x-4 sm:grid-cols-[120px_1fr]">
                                                <code className="font-mono text-[12.5px] font-medium text-ink">
                                                    {scope.id}
                                                </code>
                                                <div className="space-y-1">
                                                    <span className="block text-[12.5px] text-ink-secondary">
                                                        {scope.description}
                                                    </span>
                                                    {scope.isPublish && draftOnlyPolicy && (
                                                        <span className="inline-flex items-center gap-1 text-[11.5px] text-ink-muted">
                                                            <Info className="h-3 w-3 shrink-0" />
                                                            <span>
                                                                No effect while the draft-only
                                                                policy is on.
                                                            </span>
                                                        </span>
                                                    )}
                                                </div>
                                            </div>
                                        </label>
                                    );
                                })}
                            </div>
                        </div>

                        {/* Per-token Draft-only Toggle */}
                        <div className="space-y-1.5">
                            <Label className="text-[12.5px] font-semibold">Draft-only</Label>
                            <div className="flex items-center justify-between gap-4 rounded-lg border border-border bg-surface px-3.5 py-3">
                                <div className="space-y-0.5">
                                    <div className="text-[13px] font-medium text-ink">
                                        Hold published changes for review
                                    </div>
                                    <p className="text-[12px] text-ink-muted">
                                        {draftOnlyPolicy
                                            ? 'Locked on by the site-wide draft-only policy. Change it in Agent policy.'
                                            : 'Downgrade published writes from this token into the AI / MCP Inbox.'}
                                    </p>
                                </div>
                                <div className="flex shrink-0 items-center gap-2">
                                    {draftOnlyPolicy && (
                                        <Lock
                                            className="h-3.5 w-3.5 text-ink-muted"
                                            aria-hidden="true"
                                        />
                                    )}
                                    <span className="text-[12px] font-medium text-ink-secondary">
                                        {draftOnlyPolicy || tokenDraftOnly ? 'On' : 'Off'}
                                    </span>
                                    <Switch
                                        checked={draftOnlyPolicy ? true : tokenDraftOnly}
                                        disabled={draftOnlyPolicy || creating}
                                        aria-label="Hold published changes for review"
                                        onCheckedChange={(checked) => setTokenDraftOnly(checked)}
                                    />
                                </div>
                            </div>
                        </div>

                        {/* Expires + Rate Limit */}
                        <div className="grid gap-4 sm:grid-cols-[1fr_140px]">
                            <div className="space-y-1.5">
                                <Label className="text-[12.5px] font-semibold">Expires</Label>
                                <div className="flex flex-wrap items-center gap-2">
                                    <div className="inline-flex flex-wrap items-center rounded-md border border-border bg-subtle p-0.5 text-[12px]">
                                        {(
                                            [
                                                { key: '30', label: '30 days' },
                                                { key: '90', label: '90 days' },
                                                { key: '365', label: '1 year' },
                                                { key: 'never', label: 'Never' },
                                                { key: 'custom', label: 'Pick a date' },
                                            ] as const
                                        ).map((opt) => (
                                            <button
                                                key={opt.key}
                                                type="button"
                                                disabled={creating}
                                                onClick={() => setExpiryPreset(opt.key)}
                                                className={cn(
                                                    'inline-flex items-center gap-1 rounded-[4px] px-2.5 py-1 font-medium transition-colors cursor-pointer',
                                                    expiryPreset === opt.key
                                                        ? 'bg-surface text-ink shadow-xs'
                                                        : 'text-ink-muted hover:text-ink',
                                                )}
                                            >
                                                {opt.key === 'custom' && (
                                                    <Calendar className="h-3 w-3" />
                                                )}
                                                <span>{opt.label}</span>
                                            </button>
                                        ))}
                                    </div>
                                    <span className="font-mono text-[12px] text-ink-secondary tabular-nums">
                                        {computeFutureDateLabel(expiryPreset, customExpiryDate)}
                                    </span>
                                </div>
                                {expiryPreset === 'custom' && (
                                    <Input
                                        type="date"
                                        value={customExpiryDate}
                                        disabled={creating}
                                        onChange={(e) => setCustomExpiryDate(e.target.value)}
                                        className="mt-1.5 w-48 font-mono text-[12.5px]"
                                    />
                                )}
                            </div>

                            <div className="space-y-1.5">
                                <Label
                                    htmlFor="mcp-rate-limit"
                                    className="text-[12.5px] font-semibold"
                                >
                                    Rate limit
                                </Label>
                                <div className="flex items-center gap-1.5">
                                    <Input
                                        id="mcp-rate-limit"
                                        type="number"
                                        min={1}
                                        max={10000}
                                        value={rateLimitRpm}
                                        disabled={creating}
                                        onChange={(e) => setRateLimitRpm(e.target.value)}
                                        className="font-mono text-[12.5px] tabular-nums"
                                    />
                                    <span className="shrink-0 text-[12px] text-ink-muted">/min</span>
                                </div>
                            </div>
                        </div>

                        {createError && (
                            <div
                                role="alert"
                                className="flex items-start gap-2 rounded-md border border-danger-border bg-danger-soft px-3 py-2 text-[12.5px] text-danger"
                            >
                                <AlertCircle className="mt-0.5 h-4 w-4 shrink-0" />
                                <span>{createError}</span>
                            </div>
                        )}

                        <DialogFooter className="items-center justify-between border-t border-border pt-4 sm:justify-between">
                            <span className="text-[12px] text-ink-muted">
                                The token is shown once, on the next step.
                            </span>
                            <div className="flex items-center gap-2">
                                <Button
                                    type="button"
                                    variant="outline"
                                    size="sm"
                                    disabled={creating}
                                    onClick={() => setCreateOpen(false)}
                                >
                                    Cancel
                                </Button>
                                <Button
                                    type="submit"
                                    size="sm"
                                    disabled={creating}
                                    data-testid="btn-submit-create-token"
                                >
                                    {creating ? (
                                        <>
                                            <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                                            <span>Creating…</span>
                                        </>
                                    ) : (
                                        'Create token'
                                    )}
                                </Button>
                            </div>
                        </DialogFooter>
                    </form>
                </DialogContent>
            </Dialog>

            {/* One-Time Token Created Reveal Modal (`frame:0ng9zwo0tn`) */}
            <Dialog
                open={revealState !== null}
                onOpenChange={(open) => {
                    if (!open) handleCloseReveal();
                }}
            >
                <DialogContent
                    className="max-w-[640px] gap-4 p-6"
                    data-testid="token-created-dialog"
                >
                    {revealState && (
                        <>
                            <DialogHeader>
                                <div className="flex items-start gap-3">
                                    <span className="mt-0.5 grid h-8 w-8 shrink-0 place-items-center rounded-md border border-published/30 bg-published-soft text-published">
                                        <KeyRound className="h-4 w-4" strokeWidth={1.75} />
                                    </span>
                                    <div className="min-w-0 space-y-0.5">
                                        <DialogTitle className="text-[16px]">
                                            Token created ·{' '}
                                            <span className="font-mono font-medium">
                                                {revealState.record.name}
                                            </span>
                                        </DialogTitle>
                                        <DialogDescription className="text-[12.5px]">
                                            Scopes {revealState.record.scopes.join(', ')} ·{' '}
                                            {revealState.record.expiresLabel === 'Never'
                                                ? 'never expires'
                                                : `expires ${revealState.record.expiresLabel}`}
                                        </DialogDescription>
                                    </div>
                                </div>
                            </DialogHeader>

                            {/* One-Time Secret Input + Copy */}
                            <div className="space-y-2">
                                <Label
                                    htmlFor="created-pat-plaintext"
                                    className="text-[12.5px] font-semibold"
                                >
                                    Personal access token
                                </Label>
                                <div className="flex items-center gap-2">
                                    <Input
                                        id="created-pat-plaintext"
                                        readOnly
                                        value={revealState.plaintext}
                                        data-testid="created-token-value"
                                        onFocus={(e) => e.currentTarget.select()}
                                        className="font-mono text-[12.5px]"
                                    />
                                    <Button
                                        type="button"
                                        variant="outline"
                                        size="sm"
                                        data-testid="btn-copy-created-token"
                                        className="h-9 shrink-0 gap-1.5 px-3"
                                        onClick={async () => {
                                            if (await copyTextToClipboard(revealState.plaintext)) {
                                                setCopiedToken(true);
                                                toast.success('Copied token to clipboard.');
                                            }
                                        }}
                                    >
                                        {copiedToken ? (
                                            <Check className="h-3.5 w-3.5 text-published" />
                                        ) : (
                                            <Copy className="h-3.5 w-3.5" />
                                        )}
                                        <span>{copiedToken ? 'Copied' : 'Copy'}</span>
                                    </Button>
                                </div>

                                <div
                                    role="status"
                                    className="flex items-center gap-2 rounded-md border border-warning-border bg-warning-soft px-3 py-2 text-[12.5px] font-medium text-draft"
                                >
                                    <AlertTriangle className="h-4 w-4 shrink-0" />
                                    <span>Copy it now. You won&apos;t see it again.</span>
                                </div>
                            </div>

                            {/* Client Snippet Tabs (`frame:0ng9zwo0tn`) */}
                            <div className="space-y-2.5 pt-1">
                                <div className="flex items-center justify-between border-b border-border">
                                    <div className="flex items-center gap-4">
                                        {(
                                            [
                                                { key: 'claudeCode', label: 'Claude Code' },
                                                { key: 'cursor', label: 'Cursor' },
                                                { key: 'curl', label: 'curl' },
                                                { key: 'stdio', label: 'Local stdio' },
                                            ] as const
                                        ).map((tab) => {
                                            const active = revealSnippetTab === tab.key;
                                            return (
                                                <button
                                                    key={tab.key}
                                                    type="button"
                                                    onClick={() => {
                                                        setRevealSnippetTab(tab.key);
                                                        setCopiedSnippet(false);
                                                    }}
                                                    className={cn(
                                                        '-mb-px border-b-2 pb-2 text-[12.5px] font-medium transition-colors cursor-pointer',
                                                        active
                                                            ? 'border-signal text-ink'
                                                            : 'border-transparent text-ink-muted hover:text-ink',
                                                    )}
                                                >
                                                    {tab.label}
                                                </button>
                                            );
                                        })}
                                    </div>
                                    <code className="pb-2 font-mono text-[11px] text-ink-muted">
                                        {revealSnippetTab === 'curl' ? 'shell' : '.mcp.json'}
                                    </code>
                                </div>

                                <div className="relative rounded-lg border border-border bg-subtle/50 p-3.5">
                                    <Button
                                        type="button"
                                        variant="outline"
                                        size="sm"
                                        className="absolute right-2.5 top-2.5 h-7 gap-1.5 px-2.5 text-[11.5px]"
                                        onClick={async () => {
                                            if (await copyTextToClipboard(activeRevealSnippet)) {
                                                setCopiedSnippet(true);
                                                toast.success('Copied client configuration.');
                                                setTimeout(() => setCopiedSnippet(false), 2000);
                                            }
                                        }}
                                    >
                                        {copiedSnippet ? (
                                            <Check className="h-3.5 w-3.5 text-published" />
                                        ) : (
                                            <Copy className="h-3.5 w-3.5" />
                                        )}
                                        <span>{copiedSnippet ? 'Copied' : 'Copy'}</span>
                                    </Button>
                                    <pre className="max-h-56 overflow-auto pr-20 font-mono text-[11.5px] leading-relaxed text-ink">
                                        {activeRevealSnippet}
                                    </pre>
                                </div>
                            </div>

                            <DialogFooter className="items-center justify-between pt-2 sm:justify-between">
                                <span className="inline-flex items-center gap-1.5 text-[12px] text-ink-muted">
                                    <Kbd>Esc</Kbd>
                                    <span>to close</span>
                                </span>
                                <Button
                                    type="button"
                                    size="sm"
                                    data-testid="btn-done-token-reveal"
                                    onClick={handleCloseReveal}
                                >
                                    Done
                                </Button>
                            </DialogFooter>
                        </>
                    )}
                </DialogContent>
            </Dialog>

            {/* 480px Confirm Dialog: Revoke Token */}
            <AlertDialog
                open={revokeTarget !== null}
                onOpenChange={(open) => {
                    if (!open && !revoking) setRevokeTarget(null);
                }}
            >
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <AlertDialogTitle>
                            Revoke &ldquo;{revokeTarget?.name}&rdquo;?
                        </AlertDialogTitle>
                        <AlertDialogDescription>
                            Revoking{' '}
                            <code className="font-mono text-[12px] text-ink">
                                {revokeTarget?.tokenPrefix}…
                            </code>{' '}
                            immediately cuts off any AI agent or script authenticating with this
                            token. This action cannot be undone.
                        </AlertDialogDescription>
                    </AlertDialogHeader>
                    <AlertDialogFooter>
                        <AlertDialogCancel disabled={revoking}>Cancel</AlertDialogCancel>
                        <Button
                            type="button"
                            variant="destructive"
                            disabled={revoking}
                            data-testid="btn-confirm-revoke-token"
                            onClick={() => void handleRevokeConfirm()}
                        >
                            {revoking ? 'Revoking…' : 'Revoke token'}
                        </Button>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </>
    );
}
