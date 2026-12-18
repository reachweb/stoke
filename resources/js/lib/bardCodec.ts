/**
 * Lossless bidirectional serializer between Rust `Vec<BardNode>` (`crates/stoke-core/src/schema/field_value.rs`)
 * and TipTap v3 ProseMirror `JSONContent` (`R4.1 §1.3–1.4`).
 *
 * Invariants:
 * - Emits one `BardNode::Prose` per top-level ProseMirror block node, interleaved with
 *   `BardNode::Set` (`{ kind: 'set', id, type, enabled, values }`).
 * - Unwraps legacy/MCP `doc`-wrapped `BardNode::Prose` nodes on decode so every edit
 *   canonicalizes cleanly to single-block nodes without nested `doc` drift.
 * - Maps a pristine empty editor (`doc > [empty paragraph]`) <-> `[]`.
 * - Enforces an explicit XSS-safe URL allowlist for TipTap `Link` marks & pasted/inserted URLs.
 */

import type { JSONContent } from '@tiptap/core';
import { ulid } from 'ulid';

export interface StokeSetAttrs {
    id: string;
    blockType: string;
    enabled: boolean;
    values: Record<string, unknown>;
}

export type BardNode =
    | {
          kind: 'prose';
          node: JSONContent & { type: string };
      }
    | {
          kind: 'set';
          id: string;
          type: string;
          enabled: boolean;
          values: Record<string, unknown>;
      };

const ALLOWED_LINK_PROTOCOLS = new Set(['http:', 'https:', 'mailto:', 'tel:']);

function cloneJson<T>(value: T): T {
    if (typeof structuredClone === 'function') {
        return structuredClone(value);
    }
    return JSON.parse(JSON.stringify(value)) as T;
}

function isEmptySingleParagraph(content: JSONContent[]): boolean {
    if (content.length !== 1) return false;
    const only = content[0];
    return (
        only.type === 'paragraph' &&
        (!only.content || only.content.length === 0) &&
        (!only.attrs || Object.keys(only.attrs).length === 0)
    );
}

/**
 * Validates that a link `href` or asset URL uses a strictly allowed safe scheme:
 * - Same-origin relative path (`/docs/intro`, excluding protocol-relative `//evil.com`)
 * - Fragment anchor (`#section`)
 * - Explicit protocol in `http:`, `https:`, `mailto:`, `tel:`
 * Rejects control characters, whitespace-padded schemes, `javascript:`, `data:`, `vbscript:`, etc.
 */
export function isSafeLinkHref(rawUrl: string | null | undefined): boolean {
    if (typeof rawUrl !== 'string') return false;
    const trimmed = rawUrl.trim();
    if (!trimmed) return false;

    // Reject ASCII control chars (0x00–0x1F, 0x7F) that browsers strip during scheme sniffing.
    for (let i = 0; i < trimmed.length; i += 1) {
        const code = trimmed.charCodeAt(i);
        if (code <= 0x1f || code === 0x7f) {
            return false;
        }
    }

    if (trimmed.startsWith('/')) {
        // Block protocol-relative URLs (`//evil.example`) and backslash tricks (`/\evil.example`).
        return !trimmed.startsWith('//') && !trimmed.includes('\\');
    }

    if (trimmed.startsWith('#')) {
        return true;
    }

    try {
        const parsed = new URL(trimmed);
        return ALLOWED_LINK_PROTOCOLS.has(parsed.protocol.toLowerCase());
    } catch {
        return false;
    }
}

/**
 * Lossless decode: Rust `Vec<BardNode>` -> TipTap v3 root `doc`.
 *
 * Also gracefully accepts a legacy plain string value (turning non-empty paragraphs into
 * ProseMirror paragraph nodes) so malformed or migrated entries never crash the editor.
 */
export function bardNodesToTiptapDoc(
    nodes: readonly BardNode[] | string | null | undefined,
): JSONContent {
    if (typeof nodes === 'string') {
        const trimmed = nodes.trim();
        if (!trimmed) {
            return { type: 'doc', content: [{ type: 'paragraph' }] };
        }
        const paragraphs = trimmed.split(/\r?\n\r?\n+/).map((para) => ({
            type: 'paragraph',
            content: [{ type: 'text', text: para }],
        }));
        return { type: 'doc', content: paragraphs };
    }

    const content: JSONContent[] = [];

    for (const item of Array.isArray(nodes) ? nodes : []) {
        if (!item || typeof item !== 'object') continue;

        if (item.kind === 'prose') {
            const proseNode = item.node;
            if (!proseNode || typeof proseNode.type !== 'string') continue;

            if (proseNode.type === 'doc') {
                if (Array.isArray(proseNode.content)) {
                    for (const child of proseNode.content) {
                        if (child && typeof child.type === 'string') {
                            content.push(cloneJson(child));
                        }
                    }
                }
            } else {
                content.push(cloneJson(proseNode));
            }
        } else if (item.kind === 'set') {
            content.push({
                type: 'stokeSet',
                attrs: {
                    id:
                        typeof item.id === 'string' && item.id.trim().length > 0
                            ? item.id
                            : ulid(),
                    blockType: typeof item.type === 'string' ? item.type : '',
                    enabled: typeof item.enabled === 'boolean' ? item.enabled : true,
                    values:
                        item.values &&
                        typeof item.values === 'object' &&
                        !Array.isArray(item.values)
                            ? cloneJson(item.values)
                            : {},
                },
            });
        }
    }

    return {
        type: 'doc',
        content: content.length > 0 ? content : [{ type: 'paragraph' }],
    };
}

/**
 * Lossless encode: TipTap v3 root `doc` -> canonical Rust `Vec<BardNode>`.
 *
 * - Emits one `BardNode::Prose` per top-level ProseMirror block node and one
 *   `BardNode::Set` per `stokeSet` atom node.
 * - Maps a pristine empty editor (`doc > [empty paragraph]`) back to `[]`.
 */
export function tiptapDocToBardNodes(doc: JSONContent | null | undefined): BardNode[] {
    const children = doc?.type === 'doc' && Array.isArray(doc.content) ? doc.content : [];
    if (children.length === 0 || isEmptySingleParagraph(children)) {
        return [];
    }

    const out: BardNode[] = [];

    for (const child of children) {
        if (!child || typeof child.type !== 'string') continue;

        if (child.type === 'stokeSet') {
            const attrs = (child.attrs ?? {}) as Partial<StokeSetAttrs>;
            out.push({
                kind: 'set',
                id:
                    typeof attrs.id === 'string' && attrs.id.trim().length > 0
                        ? attrs.id
                        : ulid(),
                type: typeof attrs.blockType === 'string' ? attrs.blockType : '',
                enabled: typeof attrs.enabled === 'boolean' ? attrs.enabled : true,
                values:
                    attrs.values &&
                    typeof attrs.values === 'object' &&
                    !Array.isArray(attrs.values)
                        ? cloneJson(attrs.values as Record<string, unknown>)
                        : {},
            });
        } else {
            out.push({
                kind: 'prose',
                node: cloneJson(child) as JSONContent & { type: string },
            });
        }
    }

    return out;
}
