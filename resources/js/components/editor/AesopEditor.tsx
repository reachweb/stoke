import * as React from 'react';
import { Node, type JSONContent } from '@tiptap/core';
import CodeBlockLowlight from '@tiptap/extension-code-block-lowlight';
import Image from '@tiptap/extension-image';
import { TableKit } from '@tiptap/extension-table';
import { Placeholder } from '@tiptap/extensions';
import {
    EditorContent,
    ReactNodeViewRenderer,
    useEditor,
    type ReactNodeViewRendererOptions,
} from '@tiptap/react';
import StarterKit from '@tiptap/starter-kit';
import bash from 'highlight.js/lib/languages/bash';
import c from 'highlight.js/lib/languages/c';
import cpp from 'highlight.js/lib/languages/cpp';
import css from 'highlight.js/lib/languages/css';
import diff from 'highlight.js/lib/languages/diff';
import go from 'highlight.js/lib/languages/go';
import graphql from 'highlight.js/lib/languages/graphql';
import ini from 'highlight.js/lib/languages/ini';
import java from 'highlight.js/lib/languages/java';
import javascript from 'highlight.js/lib/languages/javascript';
import json from 'highlight.js/lib/languages/json';
import makefile from 'highlight.js/lib/languages/makefile';
import markdown from 'highlight.js/lib/languages/markdown';
import php from 'highlight.js/lib/languages/php';
import plaintext from 'highlight.js/lib/languages/plaintext';
import python from 'highlight.js/lib/languages/python';
import ruby from 'highlight.js/lib/languages/ruby';
import rust from 'highlight.js/lib/languages/rust';
import scss from 'highlight.js/lib/languages/scss';
import sql from 'highlight.js/lib/languages/sql';
import typescript from 'highlight.js/lib/languages/typescript';
import xml from 'highlight.js/lib/languages/xml';
import yaml from 'highlight.js/lib/languages/yaml';
import { createLowlight } from 'lowlight';
import { AlertCircle, Loader2, Upload } from 'lucide-react';
import { toast } from 'sonner';
import { ulid } from 'ulid';
import {
    AesopEditorProvider,
    type AesopEditorContextValue,
} from '@/components/editor/AesopContext';
import { AesopSetNodeView } from '@/components/editor/AesopSetNodeView';
import { BubbleToolbar } from '@/components/editor/BubbleToolbar';
import {
    buildSlashCommandItems,
    createSlashCommandExtension,
    exitSlashSuggestion,
    filterSlashCommandItems,
    SlashCommandMenu,
    type SlashMenuHandle,
    type SlashMenuState,
} from '@/components/editor/SlashCommandMenu';
import type { FieldRenderContext } from '@/components/fields/types';
import { MediaPickerModal } from '@/components/media/MediaPickerModal';
import { usePreviewLinkContext } from '@/components/studio/PreviewLinkContext';
import {
    aesopNodesToTiptapDoc,
    isSafeLinkHref,
    tiptapDocToAesopNodes,
    type AesopNode,
} from '@/lib/aesopCodec';
import { buildCsrfHeaders, cpFetch, resolveCpPrefixFromDom } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type { ResolvedBlockDef } from '@/types/blueprint';

declare module '@tiptap/core' {
    interface Commands<ReturnType> {
        stokeSet: {
            insertStokeSet: (
                blockType: string,
                defaultValues?: Record<string, unknown>,
            ) => ReturnType;
        };
    }
}

const lowlight = createLowlight({
    bash,
    c,
    cpp,
    css,
    diff,
    go,
    graphql,
    ini,
    java,
    javascript,
    json,
    makefile,
    markdown,
    php,
    plaintext,
    python,
    ruby,
    rust,
    scss,
    sql,
    typescript,
    xml,
    yaml,
});
lowlight.registerAlias({
    bash: ['sh', 'shell', 'zsh'],
    cpp: ['c++', 'cc', 'hpp'],
    ini: ['toml'],
    javascript: ['js', 'jsx'],
    markdown: ['md'],
    plaintext: ['plain', 'txt', 'text'],
    python: ['py'],
    ruby: ['rb'],
    rust: ['rs'],
    typescript: ['ts', 'tsx'],
    xml: ['html', 'svg'],
    yaml: ['yml'],
});

interface MinimalPmDoc {
    childCount: number;
    child(index: number): {
        type: { name: string };
        eq(other: unknown): boolean;
    };
}

/**
 * Checks whether a ProseMirror transaction added, removed, reordered (even past prose paragraphs),
 * or mutated any top-level `stokeSet` block node — without serializing the entire document via
 * `editor.getJSON()`.
 */
function transactionTouchesStokeSet(transaction: {
    steps: readonly unknown[];
    before: MinimalPmDoc;
    doc: MinimalPmDoc;
}): boolean {
    if (transaction.steps.length === 0) return false;
    const beforeSets: Array<{ index: number; node: ReturnType<MinimalPmDoc['child']> }> = [];
    for (let i = 0; i < transaction.before.childCount; i += 1) {
        const child = transaction.before.child(i);
        if (child.type.name === 'stokeSet') {
            beforeSets.push({ index: i, node: child });
        }
    }
    let afterIdx = 0;
    for (let i = 0; i < transaction.doc.childCount; i += 1) {
        const child = transaction.doc.child(i);
        if (child.type.name !== 'stokeSet') continue;
        const prev = beforeSets[afterIdx];
        if (!prev || prev.index !== i || (prev.node !== child && !prev.node.eq(child))) {
            return true;
        }
        afterIdx += 1;
    }
    return afterIdx !== beforeSets.length;
}

const ALLOWED_UPLOAD_IMAGE_MIMES = new Set([
    'image/png',
    'image/jpeg',
    'image/webp',
    'image/gif',
    'image/avif',
    'image/svg+xml',
]);

/**
 * Custom TipTap v3 `stokeSet` atom node backed by `ReactNodeViewRenderer(AesopSetNodeView)`:
 * - `atom: true`, `isolating: true`, `selectable: true`, `draggable: true`
 * - `stopEvent` allows ProseMirror drag ONLY from `[data-drag-handle]` and blocks ProseMirror
 *   from intercepting keystrokes/clicks inside `[data-stoke-set-interactive]` (`R4.1 §1.2`).
 * - `ignoreMutation: () => true` protects React-owned DOM from ProseMirror's MutationObserver.
 */
export const StokeSetExtension = Node.create({
    name: 'stokeSet',
    group: 'block',
    atom: true,
    selectable: true,
    draggable: true,
    isolating: true,

    addAttributes() {
        return {
            id: { default: '' },
            blockType: { default: '' },
            enabled: { default: true },
            values: { default: {} },
        };
    },

    parseHTML() {
        return [{ tag: 'div[data-stoke-set]' }];
    },

    renderHTML({ HTMLAttributes }) {
        return ['div', { 'data-stoke-set': String(HTMLAttributes.blockType ?? '') }];
    },

    addCommands() {
        return {
            insertStokeSet:
                (blockType: string, defaultValues: Record<string, unknown> = {}) =>
                ({ commands }) => {
                    const clonedValues =
                        typeof structuredClone === 'function'
                            ? structuredClone(defaultValues)
                            : (JSON.parse(JSON.stringify(defaultValues)) as Record<string, unknown>);
                    return commands.insertContent([
                        {
                            type: 'stokeSet',
                            attrs: {
                                id: ulid(),
                                blockType,
                                enabled: true,
                                values: clonedValues,
                            },
                        },
                        { type: 'paragraph' },
                    ]);
                },
        };
    },

    addNodeView() {
        const options: Partial<ReactNodeViewRendererOptions> = {
            stopEvent: ({ event }) => {
                const target = event.target instanceof Element ? event.target : null;
                if (!target) return false;
                if (target.closest('[data-drag-handle]')) return false;
                return Boolean(target.closest('[data-stoke-set-interactive]'));
            },
            ignoreMutation: () => true,
        };
        return ReactNodeViewRenderer(AesopSetNodeView, options);
    },
});

export interface AesopEditorProps {
    id: string;
    name: string;
    value: readonly AesopNode[] | string | null | undefined;
    onChange: (nodes: AesopNode[]) => void;
    onBlur?: () => void;
    blocks?: readonly ResolvedBlockDef[];
    placeholder?: string;
    disabled?: boolean;
    hasError?: boolean;
    rootData?: Record<string, unknown>;
    context?: FieldRenderContext;
    getErrorAtPath?: (path: string) => string | undefined;
    /** Upload endpoint aligned with `T4.10` (`POST /cp/assets/upload` -> `{ url, path, alt }`). */
    uploadUrl?: string;
    className?: string;
}

interface ActiveUpload {
    id: string;
    fileName: string;
}

/**
 * Ghost-inspired TipTap v3 Rich Text & Aesop Block Editor (`T4.8`, Paraframe `frame:md5jaw9bkw` &
 * `frame:5tkgplaq8s`):
 * - `StarterKit` v3 (`codeBlock: false`, bundled `Link` with XSS protocol allowlist & `Underline`),
 *   `Image`, `TableKit`, `Placeholder`, `CodeBlockLowlight`, `StokeSetExtension`, and `/`
 *   `SlashCommandMenu` (`@tiptap/suggestion` + `@floating-ui/dom`).
 * - `shouldRerenderOnTransaction: false` + `BubbleToolbar` via `useEditorState`.
 * - Drag-and-drop & paste image uploads to `POST /cp/assets/upload` with inline skeleton progress.
 * - Full compatibility inside stacked `SlideoutDrawer` portals (`StudioPortalContext` + 4-tier Escape).
 */
export function AesopEditor({
    id,
    name,
    value,
    onChange,
    onBlur,
    blocks = [],
    placeholder = 'Write your story, or type / to insert a block…',
    disabled = false,
    hasError = false,
    rootData = {},
    context,
    getErrorAtPath,
    uploadUrl = `${resolveCpPrefixFromDom()}/assets/upload`,
    className,
}: AesopEditorProps) {
    const fileInputRef = React.useRef<HTMLInputElement | null>(null);
    const slashMenuHandleRef = React.useRef<SlashMenuHandle | null>(null);
    const linkPopoverOpenRef = React.useRef(false);
    const onChangeRef = React.useRef(onChange);
    onChangeRef.current = onChange;

    const onBlurRef = React.useRef(onBlur);
    onBlurRef.current = onBlur;

    const blocksRef = React.useRef<readonly ResolvedBlockDef[]>(blocks);
    blocksRef.current = blocks;

    const [slashState, setSlashState] = React.useState<SlashMenuState>({
        open: false,
        query: '',
        items: [],
        range: null,
        clientRect: null,
        command: null,
    });
    const slashOpenRef = React.useRef(false);
    slashOpenRef.current = slashState.open;

    const [activeUploads, setActiveUploads] = React.useState<ActiveUpload[]>([]);
    const [uploadError, setUploadError] = React.useState<string | null>(null);
    const [dragOverCanvas, setDragOverCanvas] = React.useState(false);
    const [mediaPickerOpen, setMediaPickerOpen] = React.useState(false);
    const [expandRequest, setExpandRequest] = React.useState<{
        blockId: string;
        seq: number;
    } | null>(null);
    const expandSeqRef = React.useRef(0);
    const { registerBlockHost, unregisterBlockHost } = usePreviewLinkContext();
    const disabledRef = React.useRef(disabled);
    disabledRef.current = disabled;

    // Track last emitted serialized AesopNode[] so external form resets sync cleanly without clobbering typing.
    const initialDoc = React.useMemo(() => aesopNodesToTiptapDoc(value), []); // eslint-disable-line react-hooks/exhaustive-deps
    const lastSyncedSignatureRef = React.useRef<string>(
        JSON.stringify(tiptapDocToAesopNodes(initialDoc)),
    );
    const lastEmittedValueRef = React.useRef<readonly AesopNode[] | null>(null);
    const debounceTimerRef = React.useRef<ReturnType<typeof setTimeout> | null>(null);
    const editorInstanceRef = React.useRef<ReturnType<typeof useEditor>>(null);

    const flushEmit = React.useCallback((docJson: JSONContent) => {
        if (debounceTimerRef.current) {
            clearTimeout(debounceTimerRef.current);
            debounceTimerRef.current = null;
        }
        const encoded = tiptapDocToAesopNodes(docJson);
        const signature = JSON.stringify(encoded);
        if (signature !== lastSyncedSignatureRef.current) {
            lastSyncedSignatureRef.current = signature;
            lastEmittedValueRef.current = encoded;
            onChangeRef.current(encoded);
        }
    }, []);

    const scheduleEmit = React.useCallback(() => {
        if (debounceTimerRef.current) {
            clearTimeout(debounceTimerRef.current);
        }
        debounceTimerRef.current = setTimeout(() => {
            debounceTimerRef.current = null;
            const ed = editorInstanceRef.current;
            if (ed && !ed.isDestroyed) {
                flushEmit(ed.getJSON());
            }
        }, 40);
    }, [flushEmit]);

    React.useEffect(() => {
        if (typeof window === 'undefined') return;
        const onFlush = () => {
            const ed = editorInstanceRef.current;
            if (ed && !ed.isDestroyed) {
                flushEmit(ed.getJSON());
            }
        };
        window.addEventListener('stoke:flush-editors', onFlush);
        return () => {
            window.removeEventListener('stoke:flush-editors', onFlush);
            if (debounceTimerRef.current) {
                clearTimeout(debounceTimerRef.current);
                debounceTimerRef.current = null;
                const ed = editorInstanceRef.current;
                if (ed && !ed.isDestroyed) {
                    flushEmit(ed.getJSON());
                }
            }
        };
    }, [flushEmit]);

    const uploadImageFiles = React.useCallback(
        async (files: File[]) => {
            const ed = editorInstanceRef.current;
            if (!ed || ed.isDestroyed || disabled) return;

            const imageFiles = files.filter(
                (file) =>
                    ALLOWED_UPLOAD_IMAGE_MIMES.has(file.type.toLowerCase()) ||
                    /\.(png|jpe?g|webp|gif|avif|svg)$/i.test(file.name),
            );
            if (imageFiles.length === 0) {
                setUploadError('Only image files (PNG, JPEG, WebP, GIF, AVIF, SVG) can be uploaded.');
                return;
            }

            setUploadError(null);

            for (const file of imageFiles) {
                const uploadId = ulid();
                setActiveUploads((prev) => [...prev, { id: uploadId, fileName: file.name }]);

                try {
                    const formData = new FormData();
                    formData.append('file', file);

                    const headers: Record<string, string> = {
                        Accept: 'application/json',
                        'X-Requested-With': 'XMLHttpRequest',
                        ...buildCsrfHeaders(),
                    };

                    const resp = await cpFetch(uploadUrl, {
                        method: 'POST',
                        credentials: 'same-origin',
                        headers,
                        body: formData,
                    });

                    const payload = (await resp.json().catch(() => ({}))) as {
                        url?: string;
                        path?: string;
                        alt?: string | null;
                        message?: string;
                    };

                    if (!resp.ok || !payload.url) {
                        throw new Error(
                            payload.message || `Image upload failed (${resp.status}).`,
                        );
                    }

                    if (!isSafeLinkHref(payload.url)) {
                        throw new Error('Server returned an unsafe image URL.');
                    }

                    if (!ed.isDestroyed) {
                        const fallbackAlt = file.name.replace(/\.[^.]+$/, '').replace(/[-_]+/g, ' ');
                        ed.chain()
                            .focus()
                            .setImage({
                                src: payload.url,
                                alt: (payload.alt ?? '').trim() || fallbackAlt,
                            })
                            .run();
                        flushEmit(ed.getJSON());
                    }
                } catch (err) {
                    const msg =
                        err instanceof Error ? err.message : `Failed to upload ${file.name}.`;
                    setUploadError(msg);
                    toast.error(msg);
                } finally {
                    setActiveUploads((prev) => prev.filter((item) => item.id !== uploadId));
                }
            }
        },
        [disabled, flushEmit, uploadUrl],
    );

    const uploadImageFilesRef = React.useRef(uploadImageFiles);
    uploadImageFilesRef.current = uploadImageFiles;

    const openImagePicker = React.useCallback(() => {
        if (disabled) return;
        setMediaPickerOpen(true);
    }, [disabled]);

    const slashExtension = React.useMemo(
        () =>
            createSlashCommandExtension({
                getItems: (query) => {
                    const catalog = buildSlashCommandItems(blocksRef.current, openImagePicker);
                    return filterSlashCommandItems(catalog, query);
                },
                onStateChange: (next) => setSlashState(next),
                menuHandleRef: slashMenuHandleRef,
            }),
        [openImagePicker],
    );

    const extensions = React.useMemo(
        () => [
            StarterKit.configure({
                codeBlock: false,
                link: {
                    openOnClick: false,
                    autolink: true,
                    protocols: ['http', 'https', 'mailto', 'tel'],
                    isAllowedUri: (url) => isSafeLinkHref(url),
                    HTMLAttributes: {
                        rel: 'noopener noreferrer',
                    },
                },
                underline: {},
            }),
            Image.configure({
                allowBase64: false,
                HTMLAttributes: {
                    class: 'stoke-aesop-image',
                },
            }),
            TableKit.configure({
                table: {
                    resizable: false,
                },
            }),
            Placeholder.configure({
                placeholder: ({ node }) => {
                    if (node.type.name === 'heading') {
                        return 'Heading…';
                    }
                    return placeholder;
                },
                showOnlyWhenEditable: true,
                showOnlyCurrent: true,
            }),
            CodeBlockLowlight.configure({
                lowlight,
                defaultLanguage: 'plaintext',
            }),
            StokeSetExtension,
            slashExtension,
        ],
        [placeholder, slashExtension],
    );

    const cspNonce =
        typeof document !== 'undefined'
            ? (document
                  .querySelector<HTMLMetaElement>('meta[name="csp-nonce"]')
                  ?.getAttribute('content')
                  ?.trim() || undefined)
            : undefined;

    const editor = useEditor({
        extensions,
        content: initialDoc,
        editable: !disabled,
        injectNonce: cspNonce,
        shouldRerenderOnTransaction: false,
        immediatelyRender: true,
        editorProps: {
            attributes: {
                id,
                role: 'textbox',
                'aria-multiline': 'true',
                'aria-invalid': hasError ? 'true' : 'false',
                'data-aesop-editor': name,
                class: 'stoke-aesop-prose min-h-[220px] focus:outline-none',
            },
            handleKeyDown: (view, event) => {
                // Tier 2 of 4-tier Escape chain (`R4.1 §2.2 Rule 4`):
                // when a non-empty text selection is active (and slash/link popups aren't handling it),
                // collapse selection to caret and stop propagation so a parent Slideout stays open.
                if (
                    event.key === 'Escape' &&
                    !slashOpenRef.current &&
                    !linkPopoverOpenRef.current &&
                    !view.state.selection.empty
                ) {
                    event.preventDefault();
                    event.stopPropagation();
                    const { to } = view.state.selection;
                    editorInstanceRef.current?.commands.setTextSelection(to);
                    return true;
                }
                return false;
            },
            handleDrop: (_view, event, _slice, moved) => {
                if (moved || disabled) return false;
                const files = Array.from(event.dataTransfer?.files ?? []).filter((f) =>
                    f.type.startsWith('image/'),
                );
                if (files.length === 0) return false;
                event.preventDefault();
                setDragOverCanvas(false);
                void uploadImageFilesRef.current(files);
                return true;
            },
            handlePaste: (_view, event) => {
                if (disabled) return false;
                const items = Array.from(event.clipboardData?.items ?? []);
                const imageFiles = items
                    .filter((item) => item.kind === 'file' && item.type.startsWith('image/'))
                    .map((item) => item.getAsFile())
                    .filter((file): file is File => Boolean(file));
                if (imageFiles.length === 0) return false;
                event.preventDefault();
                void uploadImageFilesRef.current(imageFiles);
                return true;
            },
        },
        onUpdate: ({ editor: ed, transaction }) => {
            // Flush structural block/set mutations synchronously; debounce pure prose keystrokes
            // without calling `ed.getJSON()` on every keystroke.
            if (transactionTouchesStokeSet(transaction)) {
                flushEmit(ed.getJSON());
            } else {
                scheduleEmit();
            }
        },
        onBlur: ({ editor: ed }) => {
            flushEmit(ed.getJSON());
            onBlurRef.current?.();
        },
    });

    editorInstanceRef.current = editor;

    // Keep editable state synced if `disabled` toggles (e.g. while saving).
    React.useEffect(() => {
        if (editor && !editor.isDestroyed) {
            editor.setEditable(!disabled);
        }
    }, [disabled, editor]);

    // Sync external value changes (e.g. form.reset() / Discard changes / entry change).
    React.useEffect(() => {
        if (!editor || editor.isDestroyed) return;
        // O(1) fast path when React Hook Form echoes back the exact array we just emitted.
        if (value === lastEmittedValueRef.current) {
            return;
        }
        const incomingDoc = aesopNodesToTiptapDoc(value);
        const incomingSig = JSON.stringify(tiptapDocToAesopNodes(incomingDoc));
        if (incomingSig === lastSyncedSignatureRef.current) {
            return;
        }
        lastSyncedSignatureRef.current = incomingSig;
        lastEmittedValueRef.current = null;
        editor.commands.setContent(incomingDoc, { emitUpdate: false });
    }, [editor, value]);

    // Register imperative Aesop block host controller so Split-Screen Click-to-Edit can expand,
    // reorder, and hide inline `stokeSet` nodes via genuine ProseMirror transactions.
    React.useEffect(() => {
        const ownerKey = `aesop:${name}`;
        registerBlockHost(ownerKey, {
            expandBlock: (blockId) => {
                expandSeqRef.current += 1;
                setExpandRequest({ blockId, seq: expandSeqRef.current });
            },
            moveBlock: (blockId, direction) => {
                const ed = editorInstanceRef.current;
                if (!ed || ed.isDestroyed || disabledRef.current) return false;
                const { doc, tr } = ed.state;
                let foundIdx = -1;
                let foundPos = -1;
                let pos = 0;
                for (let i = 0; i < doc.childCount; i += 1) {
                    const child = doc.child(i);
                    if (child.type.name === 'stokeSet' && child.attrs?.id === blockId) {
                        foundIdx = i;
                        foundPos = pos;
                        break;
                    }
                    pos += child.nodeSize;
                }
                if (foundIdx < 0 || foundPos < 0) return false;
                const targetIdx = direction === 'up' ? foundIdx - 1 : foundIdx + 1;
                if (targetIdx < 0 || targetIdx >= doc.childCount) return false;
                const currentNode = doc.child(foundIdx);
                if (direction === 'up') {
                    const prevNode = doc.child(targetIdx);
                    const prevPos = foundPos - prevNode.nodeSize;
                    tr.delete(foundPos, foundPos + currentNode.nodeSize);
                    tr.insert(prevPos, currentNode);
                } else {
                    const nextNode = doc.child(targetIdx);
                    const afterNextPos = foundPos + currentNode.nodeSize + nextNode.nodeSize;
                    tr.insert(afterNextPos, currentNode);
                    tr.delete(foundPos, foundPos + currentNode.nodeSize);
                }
                ed.view.dispatch(tr);
                flushEmit(ed.getJSON());
                return true;
            },
            hideBlock: (blockId) => {
                const ed = editorInstanceRef.current;
                if (!ed || ed.isDestroyed || disabledRef.current) return false;
                const { doc, tr } = ed.state;
                let foundPos = -1;
                let foundAttrs: Record<string, unknown> | null = null;
                let pos = 0;
                for (let i = 0; i < doc.childCount; i += 1) {
                    const child = doc.child(i);
                    if (child.type.name === 'stokeSet' && child.attrs?.id === blockId) {
                        foundPos = pos;
                        foundAttrs = { ...(child.attrs as Record<string, unknown>) };
                        break;
                    }
                    pos += child.nodeSize;
                }
                if (foundPos < 0 || !foundAttrs) return false;
                tr.setNodeMarkup(foundPos, undefined, { ...foundAttrs, enabled: false });
                ed.view.dispatch(tr);
                flushEmit(ed.getJSON());
                return true;
            },
        });
        return () => unregisterBlockHost(ownerKey);
    }, [flushEmit, name, registerBlockHost, unregisterBlockHost]);

    const blocksByHandle = React.useMemo(
        () => new Map(blocks.map((blk) => [blk.handle, blk])),
        [blocks],
    );

    const aesopContextValue = React.useMemo<AesopEditorContextValue>(
        () => ({
            fieldPath: name,
            fieldId: id,
            blocksByHandle,
            rootData,
            fieldContext: context,
            disabled,
            getErrorAtPath,
            expandRequest,
        }),
        [blocksByHandle, context, disabled, expandRequest, getErrorAtPath, id, name, rootData],
    );

    return (
        <AesopEditorProvider value={aesopContextValue}>
            <div
                data-aesop-container={name}
                onDragOver={(e) => {
                    if (disabled) return;
                    if (Array.from(e.dataTransfer.types).includes('Files')) {
                        e.preventDefault();
                        setDragOverCanvas(true);
                    }
                }}
                onDragLeave={(e) => {
                    if (e.currentTarget === e.target) {
                        setDragOverCanvas(false);
                    }
                }}
                onDrop={(e) => {
                    setDragOverCanvas(false);
                    if (disabled || e.defaultPrevented) return;
                    const files = Array.from(e.dataTransfer?.files ?? []).filter(
                        (f) =>
                            ALLOWED_UPLOAD_IMAGE_MIMES.has(f.type.toLowerCase()) ||
                            /\.(png|jpe?g|webp|gif|avif|svg)$/i.test(f.name),
                    );
                    if (files.length === 0) return;
                    e.preventDefault();
                    void uploadImageFiles(files);
                }}
                className={cn(
                    'relative rounded-md transition-colors',
                    dragOverCanvas &&
                        'ring-2 ring-signal/40 ring-offset-2 ring-offset-canvas bg-accent-soft/20',
                    hasError && 'rounded-md border border-danger p-3 ring-3 ring-danger/15',
                    className,
                )}
            >
                {/* Hidden file input triggered by Slash menu "Image" command */}
                <input
                    ref={fileInputRef}
                    type="file"
                    accept="image/png,image/jpeg,image/webp,image/gif,image/avif,image/svg+xml"
                    className="sr-only"
                    aria-hidden="true"
                    tabIndex={-1}
                    onChange={(e) => {
                        const selected = Array.from(e.target.files ?? []);
                        e.target.value = '';
                        if (selected.length > 0) {
                            void uploadImageFiles(selected);
                        }
                    }}
                />

                {/* ProseMirror Editor Canvas */}
                <EditorContent editor={editor} />

                {/* Inline Skeleton Upload Progress (`T4.8 Step 4`) */}
                {activeUploads.length > 0 && (
                    <div
                        role="status"
                        aria-live="polite"
                        data-testid="aesop-upload-skeleton"
                        className="mt-3 space-y-2"
                    >
                        {activeUploads.map((upload) => (
                            <div
                                key={upload.id}
                                className="flex items-center gap-3 rounded-md border border-dashed border-border-strong bg-subtle/60 px-3.5 py-2.5 text-xs text-ink-secondary"
                            >
                                <Loader2
                                    className="h-4 w-4 shrink-0 animate-spin text-signal-strong"
                                    aria-hidden="true"
                                />
                                <div className="min-w-0 flex-1 space-y-1.5">
                                    <div className="flex items-center justify-between gap-2">
                                        <span className="truncate font-medium text-ink">
                                            Uploading {upload.fileName}…
                                        </span>
                                        <Upload
                                            className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                            aria-hidden="true"
                                        />
                                    </div>
                                    <div className="h-1.5 w-full overflow-hidden rounded-full bg-border">
                                        <div className="h-full w-2/3 animate-pulse rounded-full bg-signal" />
                                    </div>
                                </div>
                            </div>
                        ))}
                    </div>
                )}

                {uploadError && (
                    <div
                        role="alert"
                        className="mt-2 flex items-center justify-between gap-2 rounded-sm border border-danger-border bg-danger-soft px-3 py-2 text-xs font-medium text-danger"
                    >
                        <span className="flex items-center gap-1.5">
                            <AlertCircle className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                            <span>{uploadError}</span>
                        </span>
                        <button
                            type="button"
                            onClick={() => setUploadError(null)}
                            className="text-[11px] underline hover:opacity-80 cursor-pointer"
                        >
                            Dismiss
                        </button>
                    </div>
                )}

                {/* Floating Bubble Toolbar & Link Popover (`frame:5tkgplaq8s`) */}
                <BubbleToolbar
                    editor={editor}
                    site={context?.site}
                    disabled={disabled}
                    onLinkPopoverOpenChange={(open) => {
                        linkPopoverOpenRef.current = open;
                    }}
                />

                {/* Floating `/` Slash Command Menu (`frame:md5jaw9bkw`) */}
                <SlashCommandMenu
                    state={slashState}
                    handleRef={slashMenuHandleRef}
                    onDismiss={() => {
                        const ed = editorInstanceRef.current;
                        if (ed && !ed.isDestroyed) {
                            exitSlashSuggestion(ed.view);
                        }
                        setSlashState({
                            open: false,
                            query: '',
                            items: [],
                            range: null,
                            clientRect: null,
                            command: null,
                        });
                    }}
                />
                {/* Reusable Visual Media Picker Modal triggered by `/` Image command (`T4.10`, `frame:7fnqylbs1z`) */}
                <MediaPickerModal
                    open={mediaPickerOpen}
                    onOpenChange={setMediaPickerOpen}
                    mode="single"
                    acceptMime="images"
                    title="Insert image"
                    confirmLabel="Insert image"
                    uploadUrl={uploadUrl}
                    onSelect={(chosen) => {
                        const selected = chosen[0];
                        const ed = editorInstanceRef.current;
                        if (!selected || !ed || ed.isDestroyed) return;
                        if (!isSafeLinkHref(selected.url)) {
                            toast.error('Selected asset returned an unsafe URL.');
                            return;
                        }
                        const fallbackAlt = selected.filename
                            .replace(/\.[^.]+$/, '')
                            .replace(/[-_]+/g, ' ');
                        ed.chain()
                            .focus()
                            .setImage({
                                src: selected.url,
                                alt: (selected.alt ?? '').trim() || fallbackAlt,
                                title: selected.caption?.trim() || undefined,
                            })
                            .run();
                        flushEmit(ed.getJSON());
                    }}
                />
            </div>
        </AesopEditorProvider>
    );
}
