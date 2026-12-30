import type { FieldType, ValidationRuleDef } from '@/types/blueprint';
import type { EditableSectionDto } from '@/types/schemaBuilder';

export type FormRuntimeStatus = 'open' | 'scheduled' | 'closed' | 'limit_reached';
export type FormCapMode = 'unlimited' | 'total' | 'daily' | 'weekly' | 'monthly' | 'per_entry';
export type IpStorageMode = 'none' | 'hashed' | 'full';
export type CaptchaProvider = 'none' | 'turnstile' | 'hcaptcha' | 'altcha';
export type EmailBodyMode = 'summary' | 'markdown' | 'template';
export type SubmissionStatus = 'unread' | 'read' | 'replied' | 'archived' | 'spam';

export interface FormIndexRowDto {
    handle: string;
    title: string;
    description: string | null;
    entryScoped: boolean;
    automagicEnabled: boolean;
    publicPath: string | null;
    publicUrl: string | null;
    runtimeStatus: FormRuntimeStatus | string;
    store: boolean;
    submissionsCount: number;
    capMax: number | null;
    unreadCount: number;
    spamCount: number;
    lastSubmissionAt: string | null;
    lastSubmissionRelative: string | null;
    canManage: boolean;
    canViewSubmissions: boolean;
    builderUrl: string;
    submissionsUrl: string;
}

export interface FormStatusCountsDto {
    all: number;
    open: number;
    scheduled: number;
    closed: number;
}

export interface FormWorkspaceHeaderDto {
    handle: string;
    title: string;
    runtimeStatus: FormRuntimeStatus | string;
    automagicEnabled: boolean;
    entryScoped: boolean;
    store: boolean;
    previewPath: string | null;
    previewUrl: string | null;
    submissionsCount: number;
    unreadCount: number;
    spamCount: number;
    archivedCount: number;
    canManage: boolean;
    canViewSubmissions: boolean;
    canManageSubmissions: boolean;
    canExportSubmissions: boolean;
    canDeleteSubmissions: boolean;
}

export interface EditableFormBlueprintDto {
    handle: string;
    title: string;
    description?: string | null;
    sections: EditableSectionDto[];
    etag?: string | null;
}

export interface PresentationFieldEntryDto {
    presentation: 'heading' | 'divider' | 'paragraph';
    id?: string | null;
    text?: string | null;
    level?: number | null;
    width?: number;
    show_when?: ConditionExprDto | null;
    hide_when?: ConditionExprDto | null;
}

export type ConditionExprDto =
    | { all: ConditionExprDto[] }
    | { any: ConditionExprDto[] }
    | { not: ConditionExprDto }
    | { field: string; equals: unknown }
    | { field: string; not_equals: unknown }
    | { field: string; contains: unknown }
    | { field: string; in: unknown[] }
    | { field: string; truthy: boolean }
    | { field: string; empty: boolean }
    | Record<string, unknown>;

export interface FormInlineFieldDto {
    handle: string;
    display: string;
    type: FieldType;
    instructions?: string | null;
    required?: boolean;
    localizable?: boolean;
    width?: number;
    default?: unknown;
    validate?: ValidationRuleDef[];
    show_when?: ConditionExprDto | null;
    hide_when?: ConditionExprDto | null;
    config?: Record<string, unknown>;
}

export function isPresentationFieldEntry(
    entry: unknown,
): entry is PresentationFieldEntryDto {
    return (
        typeof entry === 'object' &&
        entry !== null &&
        'presentation' in entry &&
        typeof (entry as Record<string, unknown>).presentation === 'string'
    );
}

export interface FormFieldVariableDto {
    handle: string;
    display: string;
    fieldType: string;
    options: string[];
}

export interface MailHealthSummaryDto {
    defaultMailer: string;
    driver: string;
    queued: boolean;
    configured: boolean;
    displayLabel: string;
    warning: string | null;
}

export interface FormEmailRuleDto {
    id: string;
    name: string;
    enabled: boolean;
    to: string[];
    cc?: string[];
    bcc?: string[];
    reply_to?: string | null;
    subject: string;
    body_mode: EmailBodyMode;
    markdown_body?: string | null;
    template?: string | null;
    attach_files?: boolean;
    max_attachment_mb?: number;
    mailer?: string | null;
    send_when?: ConditionExprDto | null;
}

export interface FormSlackRuleDto {
    id: string;
    name: string;
    enabled: boolean;
    webhook_env?: string | null;
    channel?: string | null;
    message?: string | null;
    include_fields?: boolean;
    send_when?: ConditionExprDto | null;
}

export interface FormWebhookRuleDto {
    id: string;
    name: string;
    enabled: boolean;
    url: string;
    secret_env?: string | null;
    timeout_ms?: number;
    send_when?: ConditionExprDto | null;
}

export interface FormConnectConfigDto {
    emails: FormEmailRuleDto[];
    slack: FormSlackRuleDto[];
    webhooks: FormWebhookRuleDto[];
}

export interface ConnectRuleLastDeliveryDto {
    status: string;
    httpStatus: number | null;
    relativeTime: string;
    errorMessage: string | null;
}

export interface AutomagicConfigDto {
    enabled: boolean;
    title?: string | null;
    intro?: string | null;
    thank_you_title?: string | null;
    thank_you_message?: string | null;
    redirect_url?: string | null;
    closed_message?: string | null;
    noindex: boolean;
    brand_accent?: string | null;
    template?: string | null;
}

export interface FormLimitsConfigDto {
    cap_mode: FormCapMode;
    cap_count?: number | null;
    opens_at?: string | null;
    closes_at?: string | null;
    limit_reached_message?: string | null;
}

export interface FormPrivacyConfigDto {
    retention_days?: number | null;
    spam_retention_days: number;
    ip_storage: IpStorageMode;
}

export interface CaptchaConfigDto {
    provider: CaptchaProvider;
    site_key_env?: string | null;
    secret_key_env?: string | null;
    quarantine_on_failure?: boolean;
}

export interface FormSpamSettingsDto {
    honeypot_enabled: boolean;
    honeypot_field: string;
    honeypot_silent_success: boolean;
    min_fill_seconds: number;
    rate_limit_max: number;
    rate_limit_window_minutes: number;
    blocked_keywords: string[];
    blocked_emails: string[];
    blocked_ips: string[];
    captcha: CaptchaConfigDto;
}

export interface FormSettingsDto {
    title: string;
    description?: string | null;
    store: boolean;
    entryScoped: boolean;
    requireLogin: boolean;
    automagic: AutomagicConfigDto;
    limits: FormLimitsConfigDto;
    privacy: FormPrivacyConfigDto;
    spam: FormSpamSettingsDto;
}

export interface SubmissionColumnDto {
    handle: string;
    label: string;
    fieldType: string;
    displayKind: 'primary' | 'mono' | 'chip' | 'truncate' | 'text' | string;
}

export interface EntryScopeOptionDto {
    id: string;
    title: string;
    collection: string;
}

export interface SubmissionRowDto {
    submissionId: string;
    status: SubmissionStatus | string;
    isUnread: boolean;
    site: string;
    entryId: string | null;
    entryTitle: string | null;
    originUri: string | null;
    fileCount: number;
    spamReasonLabels: string[];
    cells: Record<string, string>;
    createdAt: string;
    createdRelative: string;
    createdTable: string;
}

export interface FormSubmissionCountsDto {
    total: number;
    unread: number;
    read: number;
    replied: number;
    archived: number;
    spam: number;
    lastSubmittedAt?: string | null;
}

export interface SubmissionsInboxPayloadDto {
    items: SubmissionRowDto[];
    total: number;
    page: number;
    perPage: number;
    totalPages: number;
    counts: FormSubmissionCountsDto;
}

export interface SubmissionAnswerDto {
    handle: string;
    label: string;
    fieldType: string;
    displayMode: string | null;
    maxScale: number | null;
    rawValue: unknown;
    displayValue: string;
}

export interface SubmissionAttachmentCardDto {
    fileId: string;
    fieldHandle: string;
    originalName: string;
    mimeType: string;
    kindLabel: string;
    sizeBytes: number;
    sizeLabel: string;
    storageMode: string;
    deleted: boolean;
    downloadUrl: string;
}

export interface SubmissionDeliveryRowDto {
    deliveryId: string;
    channel: string;
    ruleId: string;
    ruleName: string;
    targetSummary: string;
    status: string;
    attempts: number;
    httpStatus: number | null;
    errorMessage: string | null;
    relativeTime: string;
    canRetry: boolean;
}

export interface SubmissionNoteRowDto {
    id: number;
    authorName: string;
    authorInitials: string;
    body: string;
    createdAt: string;
    relativeTime: string;
}

export interface SubmissionDetailResponseDto {
    submissionId: string;
    formHandle: string;
    status: SubmissionStatus | string;
    spamReasonLabels: string[];
    answers: SubmissionAnswerDto[];
    attachments: SubmissionAttachmentCardDto[];
    context: {
        site: string;
        siteHandle: string;
        originUri: string | null;
        entryId: string | null;
        entryTitle: string | null;
        ipDisplay: string | null;
        userAgent: string | null;
        submittedAt: string;
        submittedLabel: string;
    };
    deliveries: SubmissionDeliveryRowDto[];
    notes: SubmissionNoteRowDto[];
    prevSubmissionId: string | null;
    nextSubmissionId: string | null;
}
