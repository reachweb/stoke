/**
 * TypeScript wire contracts for Stoke CMS Wave 6 Built-in AI Studio, Editorial Readiness,
 * Multimodal Media Actions, AI / MCP Inbox Proposals, and Settings AI (`R8.1` Wave 6).
 */

export interface AiUsageDto {
    input_tokens?: number;
    output_tokens?: number;
    cache_read_input_tokens?: number | null;
    cache_write_input_tokens?: number | null;
    reasoning_tokens?: number | null;
}

export interface GeneratedSeoMeta {
    seo_title: string;
    seo_description: string;
    excerpt: string;
    suggested_keywords: string[];
}

export interface SeoGenerationResponse {
    ok: boolean;
    entryId: string;
    collection: string;
    site: string;
    meta: GeneratedSeoMeta;
    proposalId?: number | null;
    provider?: string;
    model?: string;
    usage?: AiUsageDto;
    message?: string;
}

export interface ScoreAnswerDto {
    score: number;
    confidence: number;
    probabilities: number[];
    legend: string[];
}

export interface EditorialReadinessDto {
    has_placeholders: boolean;
    matches_tone: boolean;
    clarity: ScoreAnswerDto;
    seo_readiness: ScoreAnswerDto;
}

export interface SuggestedTaxonomyTermDto {
    slug: string;
    title: string;
    termId: string;
    probability: number;
    confidence: number;
}

export interface TaxonomyTermSuggestionsDto {
    taxonomy: string;
    taxonomyTitle: string;
    threshold: number;
    totalTerms: number;
    truncated: boolean;
    suggestions: SuggestedTaxonomyTermDto[];
}

export interface EntryClassificationResponse {
    ok: boolean;
    entryId: string;
    collection: string;
    site: string;
    readiness?: EditorialReadinessDto | null;
    taxonomies: TaxonomyTermSuggestionsDto[];
    provider?: string | null;
    model?: string | null;
    usage?: AiUsageDto;
    message?: string;
}

export interface AiConversationSummaryDto {
    id: string;
    title: string;
    meta?: Record<string, unknown> | null;
    messageCount: number;
    awaitingApproval: boolean;
    pendingApprovalCount: number;
    createdAt: string;
    updatedAt: string;
}

export interface AiPendingApprovalDto {
    id: string;
    tool: string;
    arguments: Record<string, unknown>;
    reason?: string | null;
}

export interface AiMessageContentPart {
    type: string;
    text?: string;
    id?: string;
    name?: string;
    arguments?: Record<string, unknown>;
    output?: { kind: string; value: unknown };
    failed?: boolean;
    denied?: boolean;
}

export interface AiConversationMessageDto {
    id: number;
    agent: string;
    role: 'user' | 'assistant' | 'tool' | 'system' | string;
    status: string;
    content: string;
    payload?: {
        role?: string;
        content?: AiMessageContentPart[];
    } | null;
    usage?: AiUsageDto | null;
    meta?: Record<string, unknown> | null;
    createdAt: string;
}

export interface AiConversationDetailResponse {
    ok: boolean;
    conversation: {
        id: string;
        title: string;
        meta?: Record<string, unknown> | null;
        awaitingApproval: boolean;
        createdAt: string;
        updatedAt: string;
    };
    messages: AiConversationMessageDto[];
    pendingApprovals: AiPendingApprovalDto[];
    pagination: {
        limit: number;
        hasMore: boolean;
        nextBeforeId: number | null;
    };
}

export interface AudioTranscriptSegmentDto {
    text: string;
    speaker: string;
    startSeconds?: number;
    endSeconds?: number;
    start_seconds?: number;
    end_seconds?: number;
}

export interface AudioTranscriptionResponse {
    ok: boolean;
    path: string;
    text: string;
    segments: AudioTranscriptSegmentDto[];
    savedToMeta: boolean;
    provider?: string;
    model?: string;
    message?: string;
}

export interface GenerateImageResponse {
    ok: boolean;
    path: string;
    url: string;
    mimeType: string;
    width?: number | null;
    height?: number | null;
    bytes: number;
    alt: string;
    caption?: string | null;
    credit: string;
    provider?: string;
    model?: string;
    message?: string;
}

export interface AiActiveWorkflowDto {
    runId: string;
    workflow: string;
    kind: 'editorial_task' | 'translate' | 'bulk_alt_text' | 'bulk_seo' | string;
    taskId?: string | null;
    title: string;
    subtitle: string;
    status: 'pending' | 'running' | 'waiting' | 'completed' | 'failed' | 'cancelled' | string;
    awaitingApproval: boolean;
    pendingApprovals: AiPendingApprovalDto[];
    canApprove: boolean;
    canReject: boolean;
    canCancel: boolean;
    decideUrl?: string | null;
    cancelUrl: string;
    createdRelative: string;
    processedItems?: number | null;
    totalItems?: number | null;
    succeededItems?: number | null;
    failedItems?: number | null;
    model?: string | null;
    totalTokens?: number | null;
}

export interface AiAltTextProposalDto {
    id: number;
    path: string;
    filename: string;
    thumbUrl?: string | null;
    dimensions?: string | null;
    backlinkCount: number;
    source?: 'mcp' | 'builtin_ai' | string | null;
    hasProposedAlt?: boolean;
    proposedAlt: string;
    proposedAltBySite?: Record<string, string> | null;
    proposedSite?: string | null;
    proposedCaption?: string | null;
    proposedCredit?: string | null;
    proposedFocalPoint?: [number, number] | null;
    clearAlt?: boolean;
    clearCaption?: boolean;
    clearCredit?: boolean;
    hasNonAltPatch?: boolean;
    model?: string | null;
    totalTokens?: number | null;
    createdRelative: string;
    canDecide: boolean;
    approveUrl: string;
    rejectUrl: string;
}

export interface AiSeoProposalDto {
    id: number;
    entryId: string;
    collection: string;
    collectionTitle: string;
    site: string;
    siteDomain: string;
    entryTitle: string;
    entryUri: string;
    entryStatus: string;
    missingSummary: string;
    beforeTitle?: string | null;
    beforeDescription?: string | null;
    proposedTitle: string;
    proposedDescription: string;
    proposedExcerpt?: string | null;
    model?: string | null;
    totalTokens?: number | null;
    createdRelative: string;
    canDecide: boolean;
    editUrl: string;
    approveUrl: string;
    rejectUrl: string;
}

export interface SettingsAiProviderRowDto {
    capability: string;
    label: string;
    providerChain: string;
    configured: boolean;
    policyEnabled: boolean;
}

export interface SettingsAiPayload {
    aiSettings: {
        enabled: boolean;
        draftOnlyPolicy: boolean;
        modelTier: 'cheapest' | 'balanced' | 'smartest' | string;
        dailyTokenUsage: number;
        dailyTokenBudget: number | null;
        providers: SettingsAiProviderRowDto[];
    };
    semanticSearch: {
        enabled: boolean;
        backendLabel: string;
        indexedEntries: number;
        totalEntries: number;
        lastSyncedLabel: string | null;
    };
    lastSaved?: {
        dateLabel: string;
        relativeLabel: string;
        actor: string;
        commitHash?: string | null;
    } | null;
    configPath: string;
    saveUrl: string;
    reindexEmbeddingsUrl: string;
    settingsUrl: string;
    tokensUrl: string;
}
