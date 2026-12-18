import * as React from 'react';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AesopEditor } from '@/components/editor/AesopEditor';
import { StudioPortalProvider } from '@/components/studio/StudioPortalContext';
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog';
import { TooltipProvider } from '@/components/ui/tooltip';
import {
    aesopNodesToTiptapDoc,
    isSafeLinkHref,
    tiptapDocToAesopNodes,
    type AesopNode,
} from '@/lib/aesopCodec';
import type { ResolvedBlockDef, ResolvedFieldDef } from '@/types/blueprint';

const mockToastError = vi.fn();
const mockToastSuccess = vi.fn();

vi.mock('sonner', () => ({
    toast: Object.assign(vi.fn(), {
        success: (...args: unknown[]) => mockToastSuccess(...args),
        error: (...args: unknown[]) => mockToastError(...args),
        warning: vi.fn(),
    }),
}));

const calloutBlock: ResolvedBlockDef = {
    handle: 'callout',
    title: 'Callout',
    description: 'Highlighted tip or warning card',
    icon: 'alert-circle',
    fields: [
        {
            handle: 'tone',
            display: 'Tone',
            type: 'select',
            required: false,
            localizable: false,
            width: 50,
            isMultiple: false,
            defaultValue: 'info',
            validate: [],
            config: {
                options: {
                    info: 'Info',
                    warning: 'Warning',
                },
            },
        },
        {
            handle: 'heading',
            display: 'Heading',
            type: 'text',
            required: true,
            localizable: true,
            width: 100,
            isMultiple: false,
            validate: [],
            config: {},
        },
        {
            handle: 'body',
            display: 'Body',
            type: 'textarea',
            required: false,
            localizable: true,
            width: 100,
            isMultiple: false,
            validate: [],
            config: {},
        },
    ],
};

const aesopFieldDef: ResolvedFieldDef = {
    handle: 'body',
    display: 'Body',
    type: 'aesop',
    required: false,
    localizable: true,
    width: 100,
    isMultiple: false,
    validate: [],
    config: {
        sets: ['callout'],
    },
    blocks: [calloutBlock],
};

// ============================================================================
// R4.1 §1.4 Bidirectional Codec Fixtures A, B, C & XSS Link Validation
// ============================================================================

describe('aesopCodec (R4.1 §1.4 Fixtures A–C & link safety)', () => {
    it('Fixture A: exact bijective round-trip of headings, formatted prose + marks, and inline callout set', () => {
        const fixtureA: AesopNode[] = [
            {
                kind: 'prose',
                node: {
                    type: 'heading',
                    attrs: { level: 2 },
                    content: [{ type: 'text', text: 'Deploying Stoke' }],
                },
            },
            {
                kind: 'prose',
                node: {
                    type: 'paragraph',
                    content: [
                        { type: 'text', text: 'Run ' },
                        { type: 'text', text: 'stoke validate', marks: [{ type: 'code' }] },
                        { type: 'text', text: ' before shipping — see the ' },
                        {
                            type: 'text',
                            text: 'architecture guide',
                            marks: [
                                { type: 'bold' },
                                {
                                    type: 'link',
                                    attrs: { href: '/docs/architecture', target: '_blank' },
                                },
                            ],
                        },
                        { type: 'text', text: '.' },
                    ],
                },
            },
            {
                kind: 'set',
                id: '01JFA000000000000000000001',
                type: 'callout',
                enabled: true,
                values: {
                    tone: 'warning',
                    heading: 'Draft-Only Agent Policy',
                    body: 'MCP writes without mcp:publish automatically land in the AI Approval Inbox.',
                },
            },
        ];

        const doc = aesopNodesToTiptapDoc(fixtureA);
        expect(doc.type).toBe('doc');
        expect(doc.content).toHaveLength(3);
        expect(doc.content?.[2]?.type).toBe('stokeSet');
        expect(doc.content?.[2]?.attrs?.blockType).toBe('callout');
        expect(tiptapDocToAesopNodes(doc)).toEqual(fixtureA);
    });

    it('Fixture B: exact bijective round-trip of codeBlock, image, table, disabled set, and empty doc <-> []', () => {
        const fixtureB: AesopNode[] = [
            {
                kind: 'prose',
                node: {
                    type: 'codeBlock',
                    attrs: { language: 'rust' },
                    content: [{ type: 'text', text: 'let graph = store.load();' }],
                },
            },
            {
                kind: 'prose',
                node: {
                    type: 'image',
                    attrs: {
                        src: '/img/hero/media/diagram.png?sig=abc123',
                        alt: 'Stoke ArcSwap content graph diagram',
                        title: 'Zero-lock reads',
                    },
                },
            },
            {
                kind: 'prose',
                node: {
                    type: 'table',
                    content: [
                        {
                            type: 'tableRow',
                            content: [
                                {
                                    type: 'tableHeader',
                                    content: [
                                        {
                                            type: 'paragraph',
                                            content: [{ type: 'text', text: 'Metric' }],
                                        },
                                    ],
                                },
                                {
                                    type: 'tableHeader',
                                    content: [
                                        {
                                            type: 'paragraph',
                                            content: [{ type: 'text', text: 'Target' }],
                                        },
                                    ],
                                },
                            ],
                        },
                        {
                            type: 'tableRow',
                            content: [
                                {
                                    type: 'tableCell',
                                    content: [
                                        {
                                            type: 'paragraph',
                                            content: [{ type: 'text', text: 'SSR p99' }],
                                        },
                                    ],
                                },
                                {
                                    type: 'tableCell',
                                    content: [
                                        {
                                            type: 'paragraph',
                                            content: [{ type: 'text', text: '< 2 ms' }],
                                        },
                                    ],
                                },
                            ],
                        },
                    ],
                },
            },
            {
                kind: 'set',
                id: '01JFA000000000000000000002',
                type: 'cta_banner',
                enabled: false,
                values: {
                    label: 'Seasonal Promo',
                    url: '/pricing',
                },
            },
        ];

        const doc = aesopNodesToTiptapDoc(fixtureB);
        expect(tiptapDocToAesopNodes(doc)).toEqual(fixtureB);

        // Empty document invariant
        const emptyDoc = aesopNodesToTiptapDoc([]);
        expect(emptyDoc).toEqual({ type: 'doc', content: [{ type: 'paragraph' }] });
        expect(tiptapDocToAesopNodes(emptyDoc)).toEqual([]);
    });

    it('Fixture C: unwraps legacy doc-wrapped AesopNode::Prose into canonical top-level prose blocks', () => {
        const legacyInput: AesopNode[] = [
            {
                kind: 'prose',
                node: {
                    type: 'doc',
                    content: [
                        {
                            type: 'paragraph',
                            content: [{ type: 'text', text: 'First paragraph' }],
                        },
                        {
                            type: 'paragraph',
                            content: [{ type: 'text', text: 'Second paragraph' }],
                        },
                    ],
                },
            },
            {
                kind: 'set',
                id: '01JFA000000000000000000003',
                type: 'callout',
                enabled: true,
                values: { heading: 'Note' },
            },
        ];

        const normalized = tiptapDocToAesopNodes(aesopNodesToTiptapDoc(legacyInput));
        expect(normalized).toEqual([
            {
                kind: 'prose',
                node: {
                    type: 'paragraph',
                    content: [{ type: 'text', text: 'First paragraph' }],
                },
            },
            {
                kind: 'prose',
                node: {
                    type: 'paragraph',
                    content: [{ type: 'text', text: 'Second paragraph' }],
                },
            },
            {
                kind: 'set',
                id: '01JFA000000000000000000003',
                type: 'callout',
                enabled: true,
                values: { heading: 'Note' },
            },
        ]);
    });

    it('enforces strict link XSS protocol allowlist', () => {
        expect(isSafeLinkHref('https://fieldnotes.dev/docs')).toBe(true);
        expect(isSafeLinkHref('http://localhost:8000/preview')).toBe(true);
        expect(isSafeLinkHref('mailto:team@fieldnotes.dev')).toBe(true);
        expect(isSafeLinkHref('tel:+15551234567')).toBe(true);
        expect(isSafeLinkHref('/docs/architecture')).toBe(true);
        expect(isSafeLinkHref('#section-2')).toBe(true);

        expect(isSafeLinkHref('javascript:alert(1)')).toBe(false);
        expect(isSafeLinkHref('  JaVaScRiPt:void(0)  ')).toBe(false);
        expect(isSafeLinkHref('data:text/html,<script>alert(1)</script>')).toBe(false);
        expect(isSafeLinkHref('vbscript:msgbox(1)')).toBe(false);
        expect(isSafeLinkHref('//evil.example/phish')).toBe(false);
        expect(isSafeLinkHref('/docs\\..\\secret')).toBe(false);
        expect(isSafeLinkHref('https://ok.dev/\u0007bell')).toBe(false);
        expect(isSafeLinkHref('')).toBe(false);
    });

    it('sanitizes unsafe link marks and image sources when decoding untrusted AesopNode prose', () => {
        const untrusted: AesopNode[] = [
            {
                kind: 'prose',
                node: {
                    type: 'paragraph',
                    content: [
                        {
                            type: 'text',
                            text: 'click me',
                            marks: [
                                { type: 'bold' },
                                { type: 'link', attrs: { href: 'javascript:alert(1)' } },
                            ],
                        },
                        {
                            type: 'text',
                            text: 'safe',
                            marks: [{ type: 'link', attrs: { href: '/docs/safe' } }],
                        },
                    ],
                },
            },
            {
                kind: 'prose',
                node: {
                    type: 'image',
                    attrs: { src: 'data:text/html,<script>alert(1)</script>', alt: 'xss' },
                },
            },
        ];

        const doc = aesopNodesToTiptapDoc(untrusted);
        // Unsafe image dropped, unsafe link mark stripped while preserving bold + safe link.
        expect(doc.content).toHaveLength(1);
        const paragraph = doc.content?.[0];
        expect(paragraph?.content?.[0]?.marks).toEqual([{ type: 'bold' }]);
        expect(paragraph?.content?.[1]?.marks).toEqual([
            { type: 'link', attrs: { href: '/docs/safe' } },
        ]);
    });
});

// ============================================================================
// TipTap v3 AesopEditor Integration (Slideout Portal, Slash Menu, BubbleToolbar,
// Nested Errors, Image Upload)
// ============================================================================

describe('T4.8 AesopEditor component', () => {
    const originalFetch = globalThis.fetch;

    beforeEach(() => {
        mockToastError.mockClear();
        mockToastSuccess.mockClear();
        document.cookie = 'XSRF-TOKEN=test-csrf-token; path=/';
    });

    afterEach(() => {
        globalThis.fetch = originalFetch;
    });

    it('mounts SlashCommandMenu inside SlideoutDrawer portal, respects Escape tier, and inserts inline callout set', async () => {
        const onDialogOpenChange = vi.fn();
        const latestNodes: { current: AesopNode[] } = { current: [] };

        function SlideoutHarness() {
            const [portalEl, setPortalEl] = React.useState<HTMLDivElement | null>(null);
            const [nodes, setNodes] = React.useState<AesopNode[]>([]);

            return (
                <TooltipProvider>
                    <Dialog open onOpenChange={onDialogOpenChange}>
                        <DialogContent
                            ref={setPortalEl}
                            data-testid="slideout-portal"
                            onEscapeKeyDown={(event) => {
                                const openOverlay = portalEl?.querySelector(
                                    '[data-stoke-floating-overlay]',
                                );
                                if (openOverlay) {
                                    event.preventDefault();
                                }
                            }}
                        >
                            <DialogTitle>Slideout Editor</DialogTitle>
                            <DialogDescription>Nested entry editor</DialogDescription>
                            <StudioPortalProvider container={portalEl}>
                                <AesopEditor
                                    id="field-body"
                                    name="data.body"
                                    value={nodes}
                                    onChange={(next) => {
                                        latestNodes.current = next;
                                        setNodes(next);
                                    }}
                                    blocks={aesopFieldDef.blocks}
                                    rootData={{}}
                                    context={{
                                        site: 'default',
                                        colorPresets: [],
                                        entriesByRef: {}, termsByRef: {},
                                    }}
                                />
                            </StudioPortalProvider>
                        </DialogContent>
                    </Dialog>
                </TooltipProvider>
            );
        }

        render(<SlideoutHarness />);

        const textbox = await waitFor(() => {
            const el = document.querySelector<HTMLElement>('.ProseMirror');
            expect(el).not.toBeNull();
            return el!;
        });

        // Trigger TipTap Suggestion `/` menu via ProseMirror text insertion.
        await act(async () => {
            textbox.focus();
            const textNode = document.createTextNode('/');
            const p = textbox.querySelector('p');
            if (p) {
                p.innerHTML = '';
                p.appendChild(textNode);
                const sel = window.getSelection();
                const range = document.createRange();
                range.setStart(textNode, 1);
                range.collapse(true);
                sel?.removeAllRanges();
                sel?.addRange(range);
            }
            fireEvent.input(textbox);
        });

        const slashMenu = await waitFor(() => {
            const el = document.querySelector('[data-stoke-floating-overlay]');
            expect(el).not.toBeNull();
            return el!;
        });

        const slideoutPortal = screen.getByTestId('slideout-portal');
        expect(slideoutPortal.contains(slashMenu)).toBe(true);
        expect(slashMenu).toHaveAttribute('data-stoke-floating-overlay');
        // Both Basic blocks and Inline sets (Callout) columns render inside the portal!
        expect(screen.getByRole('option', { name: /callout/i })).toBeInTheDocument();

        // Pressing Escape while slash menu is open MUST close slash menu WITHOUT closing Slideout Dialog!
        await act(async () => {
            fireEvent.keyDown(textbox, { key: 'Escape', bubbles: true });
        });
        await waitFor(() => {
            expect(document.querySelector('[data-stoke-floating-overlay]')).toBeNull();
        });
        expect(onDialogOpenChange).not.toHaveBeenCalledWith(false);

        // Clear dismissed `/` range first, then type a fresh ` /` trigger and click Callout!
        await act(async () => {
            textbox.focus();
            const p = textbox.querySelector('p');
            if (p) {
                p.textContent = 'Hello ';
                const textNode = p.firstChild;
                if (textNode) {
                    const sel = window.getSelection();
                    const range = document.createRange();
                    range.setStart(textNode, 6);
                    range.collapse(true);
                    sel?.removeAllRanges();
                    sel?.addRange(range);
                }
            }
            fireEvent.input(textbox);
        });
        await act(async () => {
            const p = textbox.querySelector('p');
            if (p) {
                p.textContent = 'Hello /';
                const textNode = p.firstChild;
                if (textNode) {
                    const sel = window.getSelection();
                    const range = document.createRange();
                    range.setStart(textNode, 7);
                    range.collapse(true);
                    sel?.removeAllRanges();
                    sel?.addRange(range);
                }
            }
            fireEvent.input(textbox);
        });

        const calloutBtn = await waitFor(() =>
            screen.getByRole('option', { name: /callout/i }),
        );
        fireEvent.mouseDown(calloutBtn);
        fireEvent.click(calloutBtn);

        await waitFor(() => {
            expect(screen.getByText('Inline set')).toBeInTheDocument();
        });

        // Dispatch flush-editors and verify emitted AesopNode::Set wire shape!
        act(() => {
            window.dispatchEvent(new CustomEvent('stoke:flush-editors'));
        });
        await waitFor(() => {
            const setNode = latestNodes.current.find((n) => n.kind === 'set');
            expect(setNode).toBeDefined();
            if (setNode && setNode.kind === 'set') {
                expect(setNode.type).toBe('callout');
                expect(setNode.enabled).toBe(true);
                expect(setNode.id.length).toBeGreaterThan(0);
                expect(setNode.values).toEqual({ tone: 'info', heading: '', body: '' });
            }
        });
    });

    it('plumbs nested server validation errors at data.body.{index}.values.{handle} and auto-expands collapsed sets', async () => {
        const initialValue: AesopNode[] = [
            {
                kind: 'prose',
                node: {
                    type: 'paragraph',
                    content: [{ type: 'text', text: 'Intro paragraph.' }],
                },
            },
            {
                kind: 'set',
                id: '01JSET00000000000000000099',
                type: 'callout',
                enabled: true,
                values: {
                    tone: 'warning',
                    heading: '',
                    body: 'Needs a heading.',
                },
            },
        ];

        const emptyErrors: Record<string, string> = {};
        const withErrors: Record<string, string> = {
            'data.body.1.values.heading': 'Heading is required.',
        };

        const { rerender } = render(
            <TooltipProvider>
                <AesopEditor
                    id="field-body"
                    name="data.body"
                    value={initialValue}
                    onChange={vi.fn()}
                    blocks={aesopFieldDef.blocks}
                    rootData={{}}
                    context={{
                        site: 'default',
                        colorPresets: [],
                        entriesByRef: {}, termsByRef: {},
                    }}
                    getErrorAtPath={(p) => emptyErrors[p]}
                />
            </TooltipProvider>,
        );

        // Collapse the callout card first.
        const collapseBtn = await waitFor(() =>
            screen.getByRole('button', { name: /collapse callout/i }),
        );
        fireEvent.click(collapseBtn);
        expect(screen.queryByLabelText(/heading/i)).not.toBeInTheDocument();

        // Now inject a nested validation error for index 1 -> `data.body.1.values.heading`.
        rerender(
            <TooltipProvider>
                <AesopEditor
                    id="field-body"
                    name="data.body"
                    value={initialValue}
                    onChange={vi.fn()}
                    blocks={aesopFieldDef.blocks}
                    rootData={{}}
                    context={{
                        site: 'default',
                        colorPresets: [],
                        entriesByRef: {}, termsByRef: {},
                    }}
                    getErrorAtPath={(p) => withErrors[p]}
                />
            </TooltipProvider>,
        );

        // Card must auto-expand and display the inline validation message!
        await waitFor(() => {
            expect(screen.getByText('Heading is required.')).toBeInTheDocument();
        });
        expect(screen.getByLabelText(/heading/i)).toBeInTheDocument();
    });

    it('uploads dropped images to POST /cp/assets/upload with inline progress and inserts image node', async () => {
        const latestNodes: { current: AesopNode[] } = { current: [] };
        let resolveUpload: ((res: Response) => void) | null = null;
        const fetchMock = vi.fn().mockImplementation(
            () =>
                new Promise<Response>((resolve) => {
                    resolveUpload = resolve;
                }),
        );
        globalThis.fetch = fetchMock as unknown as typeof fetch;

        render(
            <TooltipProvider>
                <AesopEditor
                    id="field-body"
                    name="data.body"
                    value={[]}
                    onChange={(next) => {
                        latestNodes.current = next;
                    }}
                    blocks={aesopFieldDef.blocks}
                    rootData={{}}
                    context={{
                        site: 'default',
                        colorPresets: [],
                        entriesByRef: {}, termsByRef: {},
                    }}
                />
            </TooltipProvider>,
        );

        const editorEl = await waitFor(() => {
            const el = document.querySelector<HTMLElement>('.ProseMirror');
            expect(el).not.toBeNull();
            return el!;
        });

        const file = new File(['png-bytes'], 'diagram.png', { type: 'image/png' });
        fireEvent.drop(editorEl, {
            dataTransfer: {
                files: [file],
                items: [{ kind: 'file', type: 'image/png', getAsFile: () => file }],
                types: ['Files'],
            },
        });

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledTimes(1);
        });
        expect(fetchMock.mock.calls[0][0]).toBe('/cp/assets/upload');
        expect(screen.getByText(/uploading diagram\.png/i)).toBeInTheDocument();

        // Complete upload with `{ url, path, alt }` contract aligned with T4.10.
        await act(async () => {
            resolveUpload?.(
                new Response(
                    JSON.stringify({
                        url: '/img/default/media/diagram.png',
                        path: 'media/diagram.png',
                        alt: 'Architecture diagram',
                    }),
                    { status: 201, headers: { 'Content-Type': 'application/json' } },
                ),
            );
        });

        await waitFor(() => {
            expect(screen.queryByText(/uploading diagram\.png/i)).not.toBeInTheDocument();
        });

        act(() => {
            window.dispatchEvent(new CustomEvent('stoke:flush-editors'));
        });

        await waitFor(() => {
            const imgNode = latestNodes.current.find(
                (n) => n.kind === 'prose' && n.node.type === 'image',
            );
            expect(imgNode).toBeDefined();
            if (imgNode && imgNode.kind === 'prose') {
                expect(imgNode.node.attrs?.src).toBe('/img/default/media/diagram.png');
                expect(imgNode.node.attrs?.alt).toBe('Architecture diagram');
            }
        });
    });

    it('renders BubbleToolbar formatting controls and enforces safe link URLs', async () => {
        const latestNodes: { current: AesopNode[] } = { current: [] };
        const initialValue: AesopNode[] = [
            {
                kind: 'prose',
                node: {
                    type: 'paragraph',
                    content: [{ type: 'text', text: 'Zero-JS delivery' }],
                },
            },
        ];

        render(
            <TooltipProvider>
                <AesopEditor
                    id="field-body"
                    name="data.body"
                    value={initialValue}
                    onChange={(next) => {
                        latestNodes.current = next;
                    }}
                    blocks={aesopFieldDef.blocks}
                    rootData={{}}
                    context={{
                        site: 'default',
                        colorPresets: [],
                        entriesByRef: {}, termsByRef: {},
                    }}
                />
            </TooltipProvider>,
        );

        // Select text inside ProseMirror to activate BubbleToolbar.
        const editorEl = await waitFor(() => {
            const el = document.querySelector<HTMLElement>('.ProseMirror');
            expect(el).not.toBeNull();
            return el!;
        });

        await act(async () => {
            editorEl.focus();
            const textNode = editorEl.querySelector('p')?.firstChild;
            if (textNode) {
                const range = document.createRange();
                range.setStart(textNode, 0);
                range.setEnd(textNode, 7);
                const sel = window.getSelection();
                sel?.removeAllRanges();
                sel?.addRange(range);
                document.dispatchEvent(new Event('selectionchange'));
            }
        });

        // Verify formatting toolbar buttons render inside the BubbleToolbar container.
        const boldBtn = await waitFor(() => screen.getByRole('button', { name: 'Bold' }));
        fireEvent.mouseDown(boldBtn);
        fireEvent.click(boldBtn);

        // Open Link popover and verify XSS URL rejection + safe URL acceptance.
        const linkBtn = screen.getByRole('button', { name: 'Link' });
        fireEvent.click(linkBtn);

        const urlInput = await waitFor(() => screen.getByLabelText(/link url/i));
        fireEvent.change(urlInput, { target: { value: 'javascript:alert(1)' } });
        fireEvent.click(screen.getByRole('button', { name: /^apply$/i }));

        await waitFor(() => {
            expect(screen.getByRole('alert')).toHaveTextContent(/relative \/path/i);
        });

        fireEvent.change(urlInput, { target: { value: '/docs/zero-js' } });
        fireEvent.click(screen.getByRole('button', { name: /^apply$/i }));

        act(() => {
            window.dispatchEvent(new CustomEvent('stoke:flush-editors'));
        });

        await waitFor(() => {
            const firstProse = latestNodes.current[0];
            expect(firstProse?.kind).toBe('prose');
            if (firstProse && firstProse.kind === 'prose') {
                const raw = JSON.stringify(firstProse.node);
                expect(raw).not.toContain('javascript:');
            }
        });
    });

    it('closes BubbleToolbar Link Popover on Escape inside a Slideout Dialog without closing the Slideout', async () => {
        const onDialogOpenChange = vi.fn();
        const initialValue: AesopNode[] = [
            {
                kind: 'prose',
                node: {
                    type: 'paragraph',
                    content: [{ type: 'text', text: 'Slideout link test' }],
                },
            },
        ];

        function BubbleSlideoutHarness() {
            const [portalEl, setPortalEl] = React.useState<HTMLDivElement | null>(null);
            return (
                <TooltipProvider>
                    <Dialog open onOpenChange={onDialogOpenChange}>
                        <DialogContent
                            ref={setPortalEl}
                            onEscapeKeyDown={(event) => {
                                if (
                                    portalEl?.querySelector(
                                        '[data-testid="aesop-slash-menu"], [data-testid="aesop-link-popover"]',
                                    )
                                ) {
                                    event.preventDefault();
                                }
                            }}
                        >
                            <DialogTitle>Slideout Bubble</DialogTitle>
                            <DialogDescription>Link escape test</DialogDescription>
                            <StudioPortalProvider container={portalEl}>
                                <AesopEditor
                                    id="field-body-slideout"
                                    name="data.body"
                                    value={initialValue}
                                    onChange={vi.fn()}
                                    blocks={aesopFieldDef.blocks}
                                    rootData={{}}
                                    context={{
                                        site: 'default',
                                        colorPresets: [],
                                        entriesByRef: {},
                                        termsByRef: {},
                                    }}
                                />
                            </StudioPortalProvider>
                        </DialogContent>
                    </Dialog>
                </TooltipProvider>
            );
        }

        render(<BubbleSlideoutHarness />);

        const editorEl = await waitFor(() => {
            const el = document.querySelector<HTMLElement>('.ProseMirror');
            expect(el).not.toBeNull();
            return el!;
        });

        await act(async () => {
            editorEl.focus();
            const textNode = editorEl.querySelector('p')?.firstChild;
            if (textNode) {
                const range = document.createRange();
                range.setStart(textNode, 0);
                range.setEnd(textNode, 8);
                const sel = window.getSelection();
                sel?.removeAllRanges();
                sel?.addRange(range);
                document.dispatchEvent(new Event('selectionchange'));
            }
        });

        const linkBtn = await waitFor(() => screen.getByRole('button', { name: 'Link' }));
        fireEvent.click(linkBtn);
        await waitFor(() => {
            expect(screen.getByTestId('aesop-link-popover')).toBeInTheDocument();
        });

        // Pressing Escape must close ONLY the Link Popover and NEVER close the Slideout Dialog.
        await act(async () => {
            fireEvent.keyDown(document, { key: 'Escape', bubbles: true });
        });
        await waitFor(() => {
            expect(screen.queryByTestId('aesop-link-popover')).not.toBeInTheDocument();
        });
        expect(onDialogOpenChange).not.toHaveBeenCalledWith(false);
    });
});
