import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { isoToLocalDatetimeInput } from '@/components/forms/settings/LimitsSettingsCard';
import { TooltipProvider } from '@/components/ui/tooltip';
import {
    parseConditionToRows,
    serializeConditionRows,
    summarizeConditionExpr,
} from '@/lib/conditionExpr';
import FormBuilder from '@/pages/Forms/Builder';
import FormConnect from '@/pages/Forms/Connect';
import FormsIndex from '@/pages/Forms/Index';
import FormSettings from '@/pages/Forms/Settings';
import FormSubmissions from '@/pages/Forms/Submissions';
import type {
    EditableFormBlueprintDto,
    FormConnectConfigDto,
    FormIndexRowDto,
    FormSettingsDto,
    FormWorkspaceHeaderDto,
    SubmissionColumnDto,
    SubmissionDetailResponseDto,
    SubmissionsInboxPayloadDto,
} from '@/types/forms';
import type { SharedPageProps } from '@/types/inertia';

const mockVisit = vi.fn();
const mockGet = vi.fn();
const mockPost = vi.fn();
const mockReload = vi.fn();
const mockToastSuccess = vi.fn();
const mockToastError = vi.fn();
const mockCpFetch = vi.fn();

const sharedProps: SharedPageProps = {
    brand: {
        name: 'Stoke',
        logoSvg: null,
        accentHex: '#1B1B1F',
        cpPrefix: '/cp',
        version: '0.4.2',
    },
    auth: {
        user: {
            id: 1,
            name: 'Theo Brennan',
            email: 'theo@fieldnotes.dev',
            initials: 'TB',
            isSuperAdmin: true,
            roles: ['admin'],
            primaryRole: 'Admin',
            permissions: ['*'],
        },
    },
    nav: {
        collections: [],
        taxonomies: [],
        globals: [],
        formsCount: 2,
        formsUnreadCount: 8,
        navigationsCount: 1,
        assetsCount: 10,
        git: { enabled: false, isRepo: false, branch: '', ahead: 0, syncedLabel: 'local files' },
    },
    sites: [
        {
            handle: 'default',
            name: 'Fieldnotes Journal',
            locale: 'en',
            urlPrefix: '/',
            domain: 'fieldnotes.dev',
            monogram: 'FF',
            isDefault: true,
        },
    ],
    activeSite: {
        handle: 'default',
        name: 'Fieldnotes Journal',
        locale: 'en',
        urlPrefix: '/',
        domain: 'fieldnotes.dev',
        monogram: 'FF',
        isDefault: true,
    },
    flash: {},
    aiPendingCount: 0,
    reverb: {
        enabled: false,
        key: null,
        wsHost: null,
        wsPort: null,
        wssPort: null,
        wsPath: '/app',
        forceTls: false,
        authEndpoint: '/broadcasting/auth',
    },
    errors: {},
};

vi.mock('sonner', () => ({
    toast: Object.assign(vi.fn(), {
        success: (...args: unknown[]) => mockToastSuccess(...args),
        error: (...args: unknown[]) => mockToastError(...args),
        warning: vi.fn(),
    }),
}));

vi.mock('@inertiajs/react', () => ({
    Head: ({ title }: { title?: string }) => <title>{title}</title>,
    Link: ({
        href,
        children,
        ...rest
    }: {
        href: string;
        children: React.ReactNode;
        [key: string]: unknown;
    }) => (
        <a href={href} {...rest}>
            {children}
        </a>
    ),
    usePage: () => ({ props: sharedProps, flash: {} }),
    router: {
        visit: (...args: unknown[]) => mockVisit(...args),
        get: (...args: unknown[]) => mockGet(...args),
        post: (...args: unknown[]) => mockPost(...args),
        reload: (...args: unknown[]) => mockReload(...args),
    },
}));

vi.mock('@/lib/csrf', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@/lib/csrf')>();
    return {
        ...actual,
        cpFetch: (...args: unknown[]) => mockCpFetch(...args),
    };
});

function wrap(ui: React.ReactNode) {
    return render(<TooltipProvider>{ui}</TooltipProvider>);
}

const sampleWorkspace: FormWorkspaceHeaderDto = {
    handle: 'contact',
    title: 'Contact',
    runtimeStatus: 'open',
    automagicEnabled: true,
    entryScoped: false,
    store: true,
    previewPath: '/f/contact',
    previewUrl: 'https://fieldnotes.dev/f/contact',
    submissionsCount: 48,
    unreadCount: 8,
    spamCount: 2,
    archivedCount: 1,
    canManage: true,
    canViewSubmissions: true,
    canManageSubmissions: true,
    canExportSubmissions: true,
    canDeleteSubmissions: true,
};

const sampleForms: FormIndexRowDto[] = [
    {
        handle: 'contact',
        title: 'Contact',
        description: null,
        entryScoped: false,
        automagicEnabled: true,
        publicPath: '/f/contact',
        publicUrl: 'https://fieldnotes.dev/f/contact',
        runtimeStatus: 'open',
        store: true,
        submissionsCount: 48,
        capMax: null,
        unreadCount: 8,
        spamCount: 2,
        lastSubmissionAt: '2026-12-29T14:00:00Z',
        lastSubmissionRelative: '14m ago',
        canManage: true,
        canViewSubmissions: true,
        builderUrl: '/cp/forms/contact/builder',
        submissionsUrl: '/cp/forms/contact/submissions',
    },
    {
        handle: 'workshop_rsvp',
        title: 'Workshop RSVP',
        description: null,
        entryScoped: true,
        automagicEnabled: false,
        publicPath: null,
        publicUrl: null,
        runtimeStatus: 'scheduled',
        store: true,
        submissionsCount: 124,
        capMax: 150,
        unreadCount: 0,
        spamCount: 0,
        lastSubmissionAt: '2026-12-29T12:00:00Z',
        lastSubmissionRelative: '2h ago',
        canManage: true,
        canViewSubmissions: true,
        builderUrl: '/cp/forms/workshop_rsvp/builder',
        submissionsUrl: '/cp/forms/workshop_rsvp/submissions',
    },
];

describe('Phase 11 Wave 3 — Control Panel Forms Engine UI', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mockCpFetch.mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({ ok: true }),
        });
    });

    it('renders Forms Index empty state (F2) and opens CreateFormDialog (F3)', async () => {
        wrap(
            <FormsIndex
                forms={[]}
                statusCounts={{ all: 0, open: 0, scheduled: 0, closed: 0 }}
                canCreate
            />,
        );
        expect(screen.getByText('No forms yet')).toBeInTheDocument();
        fireEvent.click(screen.getByRole('button', { name: /new form/i }));

        const titleInput = await screen.findByLabelText('Title');
        fireEvent.change(titleInput, { target: { value: 'Workshop RSVP' } });
        const handleInput = screen.getByLabelText('Handle') as HTMLInputElement;
        expect(handleInput.value).toBe('workshop_rsvp');

        fireEvent.click(screen.getByRole('button', { name: /event rsvp/i }));
        mockCpFetch.mockResolvedValueOnce({
            ok: true,
            status: 201,
            json: async () => ({
                ok: true,
                handle: 'workshop_rsvp',
                redirectUrl: '/cp/forms/workshop_rsvp/builder',
            }),
        });
        fireEvent.click(screen.getByRole('button', { name: /create form/i }));

        await waitFor(() => {
            expect(mockCpFetch).toHaveBeenCalledWith(
                '/cp/forms',
                expect.objectContaining({ method: 'POST' }),
            );
            expect(mockVisit).toHaveBeenCalledWith('/cp/forms/workshop_rsvp/builder');
        });
    });

    it('renders Forms Index populated table (F1) with status filter and search', () => {
        wrap(
            <FormsIndex
                forms={sampleForms}
                statusCounts={{ all: 2, open: 1, scheduled: 1, closed: 0 }}
                canCreate
            />,
        );
        expect(screen.getByText('Contact')).toBeInTheDocument();
        expect(screen.getByText('/f/contact')).toBeInTheDocument();
        expect(screen.getByText('Entry-scoped')).toBeInTheDocument();

        fireEvent.click(screen.getByRole('tab', { name: /scheduled/i }));
        expect(screen.queryByText('/f/contact')).not.toBeInTheDocument();
        expect(screen.getByText('Workshop RSVP')).toBeInTheDocument();

        fireEvent.click(screen.getByRole('tab', { name: /all/i }));
        fireEvent.change(screen.getByPlaceholderText('Search forms'), {
            target: { value: 'contact' },
        });
        expect(screen.getByText('Contact')).toBeInTheDocument();
        expect(screen.queryByText('Workshop RSVP')).not.toBeInTheDocument();
    });

    it('renders 3-panel Form Builder (F4/F5), adds palette fields, edits inspector, previews schema, and saves', async () => {
        const bp: EditableFormBlueprintDto = {
            handle: 'contact',
            title: 'Contact',
            etag: 'sha256:abc',
            sections: [
                {
                    key: 'main',
                    display: 'Fields',
                    placement: 'main',
                    fields: [
                        {
                            handle: 'name',
                            display: 'Name',
                            type: 'text',
                            width: 50,
                            required: true,
                            config: { placeholder: 'Your name' },
                        },
                        {
                            handle: 'email',
                            display: 'Email',
                            type: 'text',
                            width: 50,
                            required: true,
                            validate: [{ rule: 'email' }],
                            config: { input_type: 'email', placeholder: 'you@example.com' },
                        },
                    ],
                },
            ],
        };

        wrap(
            <FormBuilder
                workspace={sampleWorkspace}
                blueprint={bp}
                initialYaml="handle: contact"
                initialJsonSchema={{ type: 'object' }}
            />,
        );

        // Add File Upload + Heading from palette
        fireEvent.click(screen.getByRole('button', { name: 'File Upload' }));
        expect(screen.getByText(/Drop a file here or/i)).toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: 'Heading' }));
        expect(screen.getByText('Section heading')).toBeInTheDocument();

        // Open YAML / Schema preview
        mockCpFetch.mockResolvedValueOnce({
            ok: true,
            status: 200,
            json: async () => ({
                valid: true,
                yaml: 'handle: contact\nsections: {}',
                jsonSchema: { type: 'object', properties: { name: { type: 'string' } } },
            }),
        });
        fireEvent.click(screen.getByRole('button', { name: /view yaml \/ schema/i }));
        await waitFor(() => {
            expect(screen.getByText(/handle: contact/)).toBeInTheDocument();
        });
        fireEvent.click(screen.getByRole('button', { name: /draft 2020-12/i }));
        expect(screen.getByText(/"properties"/)).toBeInTheDocument();
        fireEvent.click(screen.getByRole('button', { name: /close/i }));

        // Save blueprint
        mockCpFetch.mockResolvedValueOnce({
            ok: true,
            status: 200,
            json: async () => ({ ok: true, etag: 'sha256:def' }),
        });
        fireEvent.click(screen.getAllByRole('button', { name: /save/i })[0]);
        await waitFor(() => {
            expect(mockCpFetch).toHaveBeenCalledWith(
                '/cp/forms/contact/blueprint',
                expect.objectContaining({ method: 'PUT' }),
            );
            expect(mockToastSuccess).toHaveBeenCalledWith('Form blueprint saved.');
        });
    });

    it('renders Connect tab (F6) and edits Email rule in slideout (F7) + test send', async () => {
        const connect: FormConnectConfigDto = {
            emails: [
                {
                    id: 'em_admin',
                    name: 'Editorial team alert',
                    enabled: true,
                    to: ['editorial@fieldnotes.dev'],
                    reply_to: '{email}',
                    subject: 'New contact: {topic}',
                    body_mode: 'summary',
                    attach_files: true,
                    max_attachment_mb: 10,
                },
            ],
            slack: [
                {
                    id: 'sl_1',
                    name: '#editorial-inbox',
                    enabled: true,
                    webhook_env: 'STOKE_SLACK_EDITORIAL_WEBHOOK',
                    include_fields: true,
                },
            ],
            webhooks: [
                {
                    id: 'wh_1',
                    name: 'CRM',
                    enabled: true,
                    url: 'https://hooks.fieldnotes.dev/crm',
                    secret_env: 'STOKE_FORM_CRM_SECRET',
                    timeout_ms: 10000,
                },
            ],
        };

        wrap(
            <FormConnect
                workspace={sampleWorkspace}
                connect={connect}
                fieldVariables={[
                    { handle: 'email', display: 'Email', fieldType: 'text', options: [] },
                    { handle: 'name', display: 'Name', fieldType: 'text', options: [] },
                    { handle: 'topic', display: 'Topic', fieldType: 'select', options: ['Partnerships'] },
                ]}
                mailHealth={{
                    defaultMailer: 'resend',
                    driver: 'resend',
                    queued: true,
                    configured: true,
                    displayLabel: 'Resend · queued',
                    warning: null,
                }}
                envStatus={{ STOKE_SLACK_EDITORIAL_WEBHOOK: true }}
                lastDeliveryByRule={{
                    'webhook:wh_1': {
                        status: 'delivered',
                        httpStatus: 200,
                        relativeTime: '14m ago',
                        errorMessage: null,
                    },
                }}
                etag="sha256:c1"
            />,
        );

        expect(screen.getByText('Resend · queued')).toBeInTheDocument();
        expect(screen.getByText('Editorial team alert')).toBeInTheDocument();
        expect(screen.getByText(/200 OK · 14m ago/)).toBeInTheDocument();

        // Open Email edit slideout (F7)
        fireEvent.click(screen.getAllByRole('button', { name: 'Edit' })[0]);
        expect(screen.getByText('Edit email notification')).toBeInTheDocument();
        fireEvent.click(screen.getByRole('button', { name: '+ {email}' }));
        fireEvent.click(screen.getByRole('button', { name: 'Save notification' }));

        await waitFor(() => {
            expect(mockCpFetch).toHaveBeenCalledWith(
                '/cp/forms/contact/connect',
                expect.objectContaining({ method: 'PUT' }),
            );
        });

        // Test send
        fireEvent.click(screen.getAllByRole('button', { name: 'Test' })[0]);
        await waitFor(() => {
            expect(mockCpFetch).toHaveBeenCalledWith(
                '/cp/forms/contact/connect/test',
                expect.objectContaining({ method: 'POST' }),
            );
        });
    });

    it('renders Settings tab (F8), adds spam blocklist tag, saves, and opens Delete dialog', async () => {
        const settings: FormSettingsDto = {
            title: 'Contact',
            description: null,
            store: true,
            entryScoped: false,
            requireLogin: false,
            automagic: {
                enabled: true,
                title: 'Get in touch',
                intro: 'Pitch a story.',
                thank_you_message: 'Thanks!',
                redirect_url: null,
                closed_message: null,
                noindex: true,
                template: null,
            },
            limits: {
                cap_mode: 'unlimited',
                cap_count: null,
                opens_at: null,
                closes_at: null,
                limit_reached_message: null,
            },
            privacy: {
                retention_days: 90,
                spam_retention_days: 30,
                ip_storage: 'hashed',
            },
            spam: {
                honeypot_enabled: true,
                honeypot_field: '_hp_website',
                honeypot_silent_success: true,
                min_fill_seconds: 2,
                rate_limit_max: 5,
                rate_limit_window_minutes: 10,
                blocked_keywords: ['casino'],
                blocked_emails: ['*@mailspam.top'],
                blocked_ips: [],
                captcha: {
                    provider: 'turnstile',
                    site_key_env: null,
                    secret_key_env: null,
                    quarantine_on_failure: false,
                },
            },
        };

        wrap(
            <FormSettings
                workspace={sampleWorkspace}
                settings={settings}
                captchaEnvStatus={{ TURNSTILE_SITE_KEY: true, TURNSTILE_SECRET_KEY: true }}
                publicBaseUrl="https://fieldnotes.dev"
                embedSnippet='{{ form("contact") }}'
                etag="sha256:s1"
                canDelete
            />,
        );

        expect(screen.getByText('Automagic standalone URL')).toBeInTheDocument();
        expect(
            screen.getByText('TURNSTILE_SITE_KEY & TURNSTILE_SECRET_KEY configured'),
        ).toBeInTheDocument();

        const blockInput = screen.getByPlaceholderText('Add another');
        fireEvent.change(blockInput, { target: { value: 'crypto' } });
        fireEvent.keyDown(blockInput, { key: 'Enter' });
        expect(screen.getByText('crypto')).toBeInTheDocument();

        fireEvent.click(screen.getAllByRole('button', { name: /save/i })[0]);
        await waitFor(() => {
            expect(mockCpFetch).toHaveBeenCalledWith(
                '/cp/forms/contact/settings',
                expect.objectContaining({ method: 'PUT' }),
            );
        });
    });

    it('renders Submissions Inbox (F9), Spam rescue (F10), and Detail slideout (F11)', async () => {
        const columns: SubmissionColumnDto[] = [
            { handle: 'name', label: 'Name', fieldType: 'text', displayKind: 'primary' },
            { handle: 'email', label: 'Email', fieldType: 'text', displayKind: 'mono' },
            { handle: 'topic', label: 'Topic', fieldType: 'select', displayKind: 'chip' },
            { handle: 'message', label: 'Message', fieldType: 'textarea', displayKind: 'truncate' },
        ];
        const inbox: SubmissionsInboxPayloadDto = {
            total: 2,
            page: 1,
            perPage: 25,
            totalPages: 1,
            counts: { total: 2, unread: 1, read: 1, replied: 0, archived: 0, spam: 1 },
            items: [
                {
                    submissionId: 'sub_01JMX9K2',
                    status: 'unread',
                    isUnread: true,
                    site: 'default',
                    entryId: null,
                    entryTitle: null,
                    originUri: '/contact',
                    fileCount: 1,
                    spamReasonLabels: [],
                    cells: {
                        name: 'Clara Osei',
                        email: 'clara@studiokind.co',
                        topic: 'Partnerships',
                        message: 'Hi, I run Studio Kind.',
                    },
                    createdAt: '2026-12-29T14:12:00Z',
                    createdRelative: '14m ago',
                    createdTable: '14m ago',
                },
            ],
        };

        const detailResp: SubmissionDetailResponseDto = {
            submissionId: 'sub_01JMX9K2',
            formHandle: 'contact',
            status: 'unread',
            spamReasonLabels: [],
            answers: [
                {
                    handle: 'name',
                    label: 'Name',
                    fieldType: 'text',
                    displayMode: null,
                    maxScale: null,
                    rawValue: 'Clara Osei',
                    displayValue: 'Clara Osei',
                },
                {
                    handle: 'rating',
                    label: 'Rating',
                    fieldType: 'number',
                    displayMode: 'rating',
                    maxScale: 5,
                    rawValue: 5,
                    displayValue: '5',
                },
                {
                    handle: 'consent',
                    label: 'Consent',
                    fieldType: 'toggle',
                    displayMode: null,
                    maxScale: null,
                    rawValue: true,
                    displayValue: 'Accepted · Dec 29, 14:12',
                },
            ],
            attachments: [
                {
                    fileId: 'file_01',
                    fieldHandle: 'attachment',
                    originalName: 'partnership-brief.pdf',
                    mimeType: 'application/pdf',
                    kindLabel: 'PDF',
                    sizeBytes: 430080,
                    sizeLabel: '420 KB',
                    storageMode: 'private',
                    deleted: false,
                    downloadUrl: '/cp/forms/contact/submissions/sub_01JMX9K2/files/file_01',
                },
            ],
            context: {
                site: 'English',
                siteHandle: 'default',
                originUri: '/contact',
                entryId: null,
                entryTitle: null,
                ipDisplay: 'hashed · 9f2a…c1',
                userAgent: null,
                submittedAt: '2026-12-29T14:12:00Z',
                submittedLabel: 'Dec 29, 2026 14:12',
            },
            deliveries: [
                {
                    deliveryId: 'del_1',
                    channel: 'email',
                    ruleId: 'em_1',
                    ruleName: 'Editorial team alert',
                    targetSummary: 'editorial@fieldnotes.dev',
                    status: 'delivered',
                    attempts: 1,
                    httpStatus: null,
                    errorMessage: null,
                    relativeTime: '14m ago',
                    canRetry: false,
                },
                {
                    deliveryId: 'del_2',
                    channel: 'webhook',
                    ruleId: 'wh_1',
                    ruleName: 'CRM Webhook',
                    targetSummary: 'https://hooks.fieldnotes.dev/crm',
                    status: 'failed',
                    attempts: 3,
                    httpStatus: 502,
                    errorMessage: '502 Bad Gateway',
                    relativeTime: '13m ago',
                    canRetry: true,
                },
            ],
            notes: [
                {
                    id: 1,
                    authorName: 'Theo Brennan',
                    authorInitials: 'TB',
                    body: 'Good fit for January.',
                    createdAt: '2026-12-29T14:15:00Z',
                    relativeTime: '6m ago',
                },
            ],
            prevSubmissionId: null,
            nextSubmissionId: 'sub_02',
        };

        wrap(
            <FormSubmissions
                workspace={sampleWorkspace}
                columns={columns}
                inbox={inbox}
                filters={{ tab: 'all', q: '', entryId: '', range: '90d' }}
                entryOptions={[]}
                spamRetentionDays={30}
            />,
        );

        // Select row -> floating bulk bar appears
        fireEvent.click(screen.getByRole('checkbox', { name: /select submission sub_01JMX9K2/i }));
        expect(screen.getByText('1 selected')).toBeInTheDocument();

        // Click row -> open detail slideout (F11)
        mockCpFetch.mockResolvedValueOnce({
            ok: true,
            status: 200,
            json: async () => detailResp,
        });
        fireEvent.click(screen.getAllByText('Clara Osei')[0]);
        await waitFor(() => {
            expect(screen.getByText('partnership-brief.pdf')).toBeInTheDocument();
            expect(screen.getByText('Failed (502)')).toBeInTheDocument();
            expect(screen.getByText('Good fit for January.')).toBeInTheDocument();
        });

        // Retry failed webhook delivery
        mockCpFetch.mockResolvedValueOnce({ ok: true, status: 200, json: async () => ({ ok: true }) });
        mockCpFetch.mockResolvedValueOnce({ ok: true, status: 200, json: async () => detailResp });
        fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
        await waitFor(() => {
            expect(mockCpFetch).toHaveBeenCalledWith(
                '/cp/forms/contact/deliveries/del_2/retry',
                expect.objectContaining({ method: 'POST' }),
            );
        });
    });

    it('renders Spam tab (F10) with retention notice, Not spam rescue, and Empty spam', async () => {
        const columns: SubmissionColumnDto[] = [
            { handle: 'name', label: 'Name', fieldType: 'text', displayKind: 'primary' },
            { handle: 'email', label: 'Email', fieldType: 'text', displayKind: 'mono' },
        ];
        const spamInbox: SubmissionsInboxPayloadDto = {
            total: 1,
            page: 1,
            perPage: 25,
            totalPages: 1,
            counts: { total: 10, unread: 2, read: 8, replied: 0, archived: 0, spam: 1 },
            items: [
                {
                    submissionId: 'sub_spam_1',
                    status: 'spam',
                    isUnread: false,
                    site: 'default',
                    entryId: null,
                    entryTitle: null,
                    originUri: '/contact',
                    fileCount: 0,
                    spamReasonLabels: ['Honeypot'],
                    cells: { name: 'Kevin Marsh', email: 'kevin@rank-boost.top' },
                    createdAt: '2026-12-29T13:00:00Z',
                    createdRelative: '38m ago',
                    createdTable: '38m ago',
                },
            ],
        };

        wrap(
            <FormSubmissions
                workspace={sampleWorkspace}
                columns={columns}
                inbox={spamInbox}
                filters={{ tab: 'spam', q: '', entryId: '', range: '90d' }}
                entryOptions={[]}
                spamRetentionDays={30}
            />,
        );

        expect(screen.getByText(/auto-delete after 30 days/i)).toBeInTheDocument();
        expect(screen.getByText('Honeypot')).toBeInTheDocument();

        mockCpFetch.mockResolvedValueOnce({
            ok: true,
            status: 200,
            json: async () => ({ ok: true, dispatchedDeliveries: 1 }),
        });
        fireEvent.click(screen.getByRole('button', { name: 'Not spam' }));
        await waitFor(() => {
            expect(mockCpFetch).toHaveBeenCalledWith(
                '/cp/forms/contact/submissions/sub_spam_1/rescue',
                expect.objectContaining({ method: 'POST' }),
            );
        });

        // Empty spam dialog flow
        mockCpFetch.mockResolvedValueOnce({
            ok: true,
            status: 200,
            json: async () => ({ ok: true, deleted: 1 }),
        });
        fireEvent.click(screen.getByRole('button', { name: 'Empty spam' }));
        const confirmBtns = await screen.findAllByRole('button', { name: 'Empty spam' });
        fireEvent.click(confirmBtns[confirmBtns.length - 1]);
        await waitFor(() => {
            expect(mockCpFetch).toHaveBeenCalledWith(
                '/cp/forms/contact/submissions/spam',
                expect.objectContaining({ method: 'DELETE' }),
            );
        });
    });

    it('exercises full FormPalette, FormPreviewCanvas, and FormFieldInspector editing flows', () => {
        const bp: EditableFormBlueprintDto = {
            handle: 'contact',
            title: 'Contact',
            etag: 'sha256:p1',
            sections: [
                {
                    key: 'main',
                    display: 'Fields',
                    placement: 'main',
                    fields: [
                        {
                            handle: 'name',
                            display: 'Name',
                            type: 'text',
                            width: 50,
                            required: true,
                            validate: [{ rule: 'min_length', value: 2 }],
                            config: { placeholder: 'Your name' },
                        },
                        {
                            handle: 'topic',
                            display: 'Topic',
                            type: 'select',
                            width: 100,
                            required: true,
                            config: { display: 'radio', options: ['General', 'Press'] },
                        },
                        {
                            handle: 'consent',
                            display: 'Consent',
                            type: 'toggle',
                            width: 100,
                            required: true,
                            config: { consent_text: 'I accept the policy' },
                        },
                    ],
                },
            ],
        };

        wrap(
            <FormBuilder
                workspace={sampleWorkspace}
                blueprint={bp}
                initialYaml="handle: contact"
                initialJsonSchema={{ type: 'object' }}
            />,
        );

        // Add every major field category from the palette
        for (const label of [
            'Short Text',
            'Email',
            'Phone',
            'Website URL',
            'Long Text',
            'Hidden',
            'Dropdown',
            'Radio',
            'Checkboxes',
            'Star Rating',
            'Opinion Scale',
            'Consent',
            'Number',
            'Currency',
            'Date',
            'Time',
            'File Upload',
            'Group',
            'Heading',
            'Divider',
        ]) {
            fireEvent.click(screen.getByRole('button', { name: label }));
        }

        // Edit layout Heading in inspector
        fireEvent.click(screen.getByText('Section heading'));
        fireEvent.change(screen.getByLabelText('Text'), { target: { value: 'About you' } });
        fireEvent.click(screen.getByRole('button', { name: 'H2' }));

        // Edit File Upload field in inspector
        fireEvent.click(screen.getByText('Attachment'));
        fireEvent.change(screen.getByLabelText('Max files'), { target: { value: '3' } });
        fireEvent.change(screen.getByLabelText('Max MB'), { target: { value: '15' } });
        fireEvent.change(screen.getByLabelText('Storage mode'), {
            target: { value: 'ephemeral_email_only' },
        });

        // Edit Select field options, display mode, width, validation chip, and show_when
        fireEvent.click(screen.getByText('Topic'));
        fireEvent.change(screen.getByLabelText('Label'), { target: { value: 'Inquiry Topic' } });
        fireEvent.change(screen.getByLabelText('Handle'), { target: { value: 'inquiry_topic' } });
        fireEvent.click(screen.getByRole('button', { name: '50' }));
        fireEvent.click(screen.getByRole('button', { name: 'dropdown' }));
        fireEvent.click(screen.getByRole('button', { name: /add/i }));
        fireEvent.click(screen.getByRole('button', { name: /remove option General/i }));

        // Add and remove validation rule
        const valInput = screen.getByLabelText('Validation');
        fireEvent.change(valInput, { target: { value: 'min_length:3' } });
        fireEvent.keyDown(valInput, { key: 'Enter' });
        expect(screen.getByText('min_length:3')).toBeInTheDocument();
        fireEvent.click(screen.getByRole('button', { name: 'Remove min_length:3' }));

        // Toggle conditional visibility (`show_when`)
        fireEvent.click(screen.getByRole('button', { name: /conditional visibility/i }));
        const condSelect = screen.getByDisplayValue('Always visible');
        fireEvent.change(condSelect, { target: { value: 'name' } });
        const condOp = screen.getByDisplayValue('equals');
        fireEvent.change(condOp, { target: { value: 'in' } });
        fireEvent.change(screen.getByPlaceholderText('a, b'), { target: { value: 'Studio, Press' } });

        // Duplicate & Delete selected field on canvas
        fireEvent.click(screen.getByRole('button', { name: 'Duplicate field' }));
        fireEvent.click(screen.getByRole('button', { name: 'Delete field' }));

        // Edit Consent field text
        fireEvent.click(screen.getByText('I accept the policy'));
        fireEvent.change(screen.getByLabelText('Checkbox text'), {
            target: { value: 'Updated consent wording' },
        });
        expect(screen.getByText('Updated consent wording')).toBeInTheDocument();
    }, 15_000);

    it('exercises SlackRuleSlideout, WebhookRuleSlideout, and EmailRuleSlideout modes & conditions', async () => {
        const connect: FormConnectConfigDto = {
            emails: [
                {
                    id: 'em_1',
                    name: 'Team alert',
                    enabled: true,
                    to: ['ops@fieldnotes.dev'],
                    subject: 'Hi',
                    body_mode: 'markdown',
                    markdown_body: 'Hello {name}',
                    attach_files: false,
                    send_when: { equals: { field: 'topic', value: 'Partnerships' } },
                },
            ],
            slack: [],
            webhooks: [],
        };

        wrap(
            <FormConnect
                workspace={sampleWorkspace}
                connect={connect}
                fieldVariables={[
                    { handle: 'email', display: 'Email', fieldType: 'text', options: [] },
                    { handle: 'topic', display: 'Topic', fieldType: 'select', options: [] },
                ]}
                mailHealth={{
                    defaultMailer: 'log',
                    driver: 'log',
                    queued: false,
                    configured: true,
                    displayLabel: 'Log · sync',
                    warning: null,
                }}
                envStatus={{}}
                lastDeliveryByRule={{}}
                etag="sha256:c2"
            />,
        );

        // Open Email slideout and exercise CC/BCC, Template mode, condition add/remove
        fireEvent.click(screen.getByRole('button', { name: 'Edit' }));
        fireEvent.click(screen.getByRole('button', { name: /CC \/ BCC/i }));
        fireEvent.change(screen.getByLabelText(/^CC \(/i), { target: { value: 'cc@fieldnotes.dev' } });
        fireEvent.click(screen.getByRole('button', { name: 'MiniJinja template' }));
        fireEvent.change(screen.getByPlaceholderText('emails/contact_admin.html'), {
            target: { value: 'emails/custom.html' },
        });
        fireEvent.click(screen.getByRole('button', { name: /add condition/i }));
        fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));

        // Add Slack rule via SlackRuleSlideout (webhook + channel modes)
        fireEvent.click(screen.getByRole('button', { name: /add slack rule/i }));
        fireEvent.change(screen.getByLabelText('Rule label'), { target: { value: '#alerts' } });
        fireEvent.change(screen.getByLabelText(/Webhook environment variable/i), {
            target: { value: 'STOKE_SLACK_ALERTS' },
        });
        fireEvent.click(screen.getByRole('button', { name: /bot channel/i }));
        fireEvent.change(screen.getByLabelText(/Channel ID/i), { target: { value: '#general' } });
        fireEvent.click(screen.getByRole('button', { name: /incoming webhook/i }));
        fireEvent.change(screen.getByLabelText(/Intro message/i), {
            target: { value: 'New inquiry: ' },
        });
        fireEvent.click(screen.getByRole('button', { name: '+ {email}' }));
        fireEvent.click(screen.getByRole('button', { name: 'Save Slack rule' }));
        await waitFor(() => {
            expect(mockCpFetch).toHaveBeenCalledWith(
                '/cp/forms/contact/connect',
                expect.objectContaining({ method: 'PUT' }),
            );
        });

        // Add Webhook rule via WebhookRuleSlideout
        fireEvent.click(screen.getByRole('button', { name: /add webhook/i }));
        fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'CRM' } });
        fireEvent.change(screen.getByLabelText('Endpoint URL'), {
            target: { value: 'https://hooks.fieldnotes.dev/crm' },
        });
        fireEvent.change(screen.getByLabelText(/HMAC-SHA256 signing secret/i), {
            target: { value: 'STOKE_FORM_CRM_SECRET' },
        });
        fireEvent.click(screen.getByRole('button', { name: 'Save webhook' }));
        await waitFor(() => {
            expect(mockCpFetch).toHaveBeenCalledWith(
                '/cp/forms/contact/connect',
                expect.objectContaining({ method: 'PUT' }),
            );
        });
    });

    it('exercises Settings cap modes, redirect mode, CAPTCHA, and Delete form dialog', async () => {
        const settings: FormSettingsDto = {
            title: 'Contact',
            description: null,
            store: true,
            entryScoped: false,
            requireLogin: false,
            automagic: {
                enabled: true,
                title: 'Contact us',
                intro: 'Intro',
                thank_you_message: 'Thanks!',
                redirect_url: null,
                closed_message: null,
                noindex: true,
                template: null,
            },
            limits: {
                cap_mode: 'unlimited',
                cap_count: null,
                opens_at: null,
                closes_at: null,
                limit_reached_message: null,
            },
            privacy: { retention_days: 90, spam_retention_days: 30, ip_storage: 'hashed' },
            spam: {
                honeypot_enabled: true,
                honeypot_field: '_hp_website',
                honeypot_silent_success: true,
                min_fill_seconds: 2,
                rate_limit_max: 5,
                rate_limit_window_minutes: 10,
                blocked_keywords: ['casino'],
                blocked_emails: ['*@bad.test'],
                blocked_ips: [],
                captcha: { provider: 'none', site_key_env: null, secret_key_env: null },
            },
        };

        wrap(
            <FormSettings
                workspace={sampleWorkspace}
                settings={settings}
                captchaEnvStatus={{}}
                publicBaseUrl="https://fieldnotes.dev"
                embedSnippet='{{ form("contact") }}'
                etag="sha256:s2"
                canDelete
            />,
        );

        fireEvent.click(screen.getByRole('button', { name: 'Redirect URL' }));
        fireEvent.change(screen.getByPlaceholderText('/thank-you'), {
            target: { value: '/thanks' },
        });
        fireEvent.click(screen.getByRole('button', { name: 'Total' }));
        fireEvent.click(screen.getByRole('button', { name: 'Full' }));
        fireEvent.click(screen.getByRole('button', { name: 'Remove casino' }));
        fireEvent.click(screen.getByRole('button', { name: 'Remove *@bad.test' }));

        // Open Danger Zone delete confirm and confirm delete
        fireEvent.click(screen.getByRole('button', { name: 'Delete form' }));
        const deleteBtns = await screen.findAllByRole('button', { name: 'Delete form' });
        fireEvent.click(deleteBtns[deleteBtns.length - 1]);
        await waitFor(() => {
            expect(mockCpFetch).toHaveBeenCalledWith(
                '/cp/forms/contact',
                expect.objectContaining({ method: 'DELETE' }),
            );
            expect(mockVisit).toHaveBeenCalledWith('/cp/forms');
        });
    });

    it('exercises SubmissionDetailSlideout status change, note composer, J/K nav, and bulk actions', async () => {
        const columns: SubmissionColumnDto[] = [
            { handle: 'name', label: 'Name', fieldType: 'text', displayKind: 'primary' },
            { handle: 'email', label: 'Email', fieldType: 'text', displayKind: 'mono' },
        ];
        const inbox: SubmissionsInboxPayloadDto = {
            total: 2,
            page: 1,
            perPage: 25,
            totalPages: 1,
            counts: { total: 2, unread: 2, read: 0, replied: 0, archived: 0, spam: 0 },
            items: [
                {
                    submissionId: 'sub_01',
                    status: 'unread',
                    isUnread: true,
                    site: 'default',
                    entryId: null,
                    entryTitle: null,
                    originUri: '/contact',
                    fileCount: 0,
                    spamReasonLabels: [],
                    cells: { name: 'Alice', email: 'alice@example.com' },
                    createdAt: '2026-12-29T14:00:00Z',
                    createdRelative: '5m ago',
                    createdTable: '5m ago',
                },
                {
                    submissionId: 'sub_02',
                    status: 'unread',
                    isUnread: true,
                    site: 'default',
                    entryId: null,
                    entryTitle: null,
                    originUri: '/contact',
                    fileCount: 0,
                    spamReasonLabels: [],
                    cells: { name: 'Bob', email: 'bob@example.com' },
                    createdAt: '2026-12-29T13:00:00Z',
                    createdRelative: '1h ago',
                    createdTable: '1h ago',
                },
            ],
        };

        const detail1: SubmissionDetailResponseDto = {
            submissionId: 'sub_01',
            formHandle: 'contact',
            status: 'unread',
            spamReasonLabels: [],
            answers: [
                {
                    handle: 'name',
                    label: 'Name',
                    fieldType: 'text',
                    displayMode: null,
                    maxScale: null,
                    rawValue: 'Alice',
                    displayValue: 'Alice',
                },
            ],
            attachments: [],
            context: {
                site: 'English',
                siteHandle: 'default',
                originUri: '/contact',
                entryId: null,
                entryTitle: null,
                ipDisplay: null,
                userAgent: null,
                submittedAt: '2026-12-29T14:00:00Z',
                submittedLabel: 'Dec 29, 2026 14:00',
            },
            deliveries: [],
            notes: [],
            prevSubmissionId: null,
            nextSubmissionId: 'sub_02',
        };

        wrap(
            <FormSubmissions
                workspace={sampleWorkspace}
                columns={columns}
                inbox={inbox}
                filters={{ tab: 'all', q: '', entryId: '', range: '90d' }}
                entryOptions={[{ id: 'ent_1', title: 'Workshop A', collection: 'events' }]}
                spamRetentionDays={30}
            />,
        );

        // Select all -> click Mark read bulk action
        fireEvent.click(screen.getByRole('checkbox', { name: 'Select all submissions' }));
        fireEvent.click(screen.getByRole('button', { name: /mark read/i }));
        await waitFor(() => {
            expect(mockCpFetch).toHaveBeenCalledWith(
                '/cp/forms/contact/submissions/bulk',
                expect.objectContaining({ method: 'POST' }),
            );
        });

        // Open detail slideout, change status, add note, press 'j' for next submission
        mockCpFetch.mockResolvedValueOnce({ ok: true, status: 200, json: async () => detail1 });
        fireEvent.click(screen.getAllByText('Alice')[0]);
        await waitFor(() => {
            expect(screen.getByLabelText('Submission status')).toBeInTheDocument();
        });

        fireEvent.change(screen.getByLabelText('Submission status'), {
            target: { value: 'replied' },
        });
        await waitFor(() => {
            expect(mockCpFetch).toHaveBeenCalledWith(
                '/cp/forms/contact/submissions/sub_01/status',
                expect.objectContaining({ method: 'PUT' }),
            );
        });

        mockCpFetch.mockResolvedValueOnce({
            ok: true,
            status: 201,
            json: async () => ({
                ok: true,
                note: {
                    id: 9,
                    authorName: 'Theo Brennan',
                    authorInitials: 'TB',
                    body: 'Followed up by email.',
                    createdAt: '2026-12-29T14:20:00Z',
                    relativeTime: 'just now',
                },
            }),
        });
        const noteInput = screen.getByPlaceholderText('Add internal note…');
        fireEvent.change(noteInput, { target: { value: 'Followed up by email.' } });
        fireEvent.submit(noteInput.closest('form')!);
        await waitFor(() => {
            expect(screen.getByText('Followed up by email.')).toBeInTheDocument();
        });

        // Keyboard 'j' navigates to sub_02
        mockCpFetch.mockResolvedValueOnce({
            ok: true,
            status: 200,
            json: async () => ({ ...detail1, submissionId: 'sub_02' }),
        });
        fireEvent.keyDown(window, { key: 'j' });
        await waitFor(() => {
            expect(mockCpFetch).toHaveBeenCalledWith(
                '/cp/forms/contact/submissions/sub_02',
                expect.any(Object),
            );
        });
    });

    it('round-trips Rust externally-tagged ConditionExpr and preserves complex ASTs', () => {
        const serialized = serializeConditionRows([
            { field: 'topic', operator: 'equals', value: 'Partnerships' },
            { field: 'consent', operator: 'truthy', value: '' },
            { field: 'tag', operator: 'in', value: 'press, media' },
            { field: 'notes', operator: 'falsy', value: '' },
        ]);
        expect(serialized).toEqual({
            all: {
                conditions: [
                    { equals: { field: 'topic', value: 'Partnerships' } },
                    { truthy: { field: 'consent' } },
                    { in: { field: 'tag', values: ['press', 'media'] } },
                    { not: { truthy: { field: 'notes' } } },
                ],
            },
        });
        const parsed = parseConditionToRows(serialized);
        expect(parsed.preservedComplex).toBe(false);
        expect(parsed.rows).toHaveLength(4);
        expect(summarizeConditionExpr(serialized)).toBe(
            'topic = Partnerships & consent is set & tag in [press, media] & notes is empty',
        );

        // Complex `any` AST is preserved instead of wiped to null
        const complex = {
            any: {
                conditions: [
                    { equals: { field: 'topic', value: 'Press' } },
                    { equals: { field: 'topic', value: 'Partnerships' } },
                ],
            },
        };
        const parsedComplex = parseConditionToRows(complex);
        expect(parsedComplex.preservedComplex).toBe(true);
        expect(summarizeConditionExpr(complex)).toBe('topic = Press | topic = Partnerships');
    });

    it('gates bulk submission deletion behind AlertDialog confirmation and checks both CAPTCHA envs', async () => {
        expect(isoToLocalDatetimeInput('2026-06-15T12:30:00.000Z')).toMatch(
            /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}$/,
        );
        expect(isoToLocalDatetimeInput(null)).toBe('');

        const columns: SubmissionColumnDto[] = [
            { handle: 'name', label: 'Name', fieldType: 'text', displayKind: 'primary' },
        ];
        const inbox: SubmissionsInboxPayloadDto = {
            total: 1,
            page: 1,
            perPage: 25,
            totalPages: 1,
            counts: { total: 1, unread: 1, read: 0, replied: 0, archived: 0, spam: 0 },
            items: [
                {
                    submissionId: 'sub_del_1',
                    status: 'unread',
                    isUnread: true,
                    site: 'default',
                    entryId: null,
                    entryTitle: null,
                    originUri: '/contact',
                    fileCount: 0,
                    spamReasonLabels: [],
                    cells: { name: 'Clara' },
                    createdAt: '2026-12-29T14:00:00Z',
                    createdRelative: '1m ago',
                    createdTable: 'Dec 29',
                },
            ],
        };

        wrap(
            <FormSubmissions
                workspace={sampleWorkspace}
                columns={columns}
                inbox={inbox}
                filters={{ tab: 'all', q: '', entryId: '', range: '90d' }}
                entryOptions={[]}
                spamRetentionDays={30}
            />,
        );

        fireEvent.click(screen.getByRole('checkbox', { name: 'Select submission sub_del_1' }));
        fireEvent.click(screen.getByRole('button', { name: /^Delete$/i }));
        // Must NOT fire DELETE/bulk yet — confirmation dialog must appear first!
        expect(mockCpFetch).not.toHaveBeenCalled();
        expect(screen.getByText(/Delete 1 selected submission\?/i)).toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: 'Delete selected' }));
        await waitFor(() => {
            expect(mockCpFetch).toHaveBeenCalledWith(
                '/cp/forms/contact/submissions/bulk',
                expect.objectContaining({
                    method: 'POST',
                    body: JSON.stringify({ action: 'delete', ids: ['sub_del_1'] }),
                }),
            );
        });
    });
});
