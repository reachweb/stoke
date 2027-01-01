/**
 * TypeScript wire contracts for Stoke CMS Control Panel Git Status, Diff, Commit,
 * GitHub Push, Background Sync Activity, Conflict Recovery, and Git Settings
 * (`T5.6`, `T9.5`, `T9.6`; Paraframe `frame:up1fxjped7`, `frame:90bfqweucb`,
 * `frame:sd4lldpdzn`, `frame:9ul5skf7tl`).
 */

export type GitRemoteProtocol = 'https' | 'ssh' | 'local' | 'unknown' | string;
export type GitTransport = 'auto' | 'local_cli' | 'github_api' | string;
export type GitPushMode = 'direct' | 'pull_request' | string;
export type GitConflictStrategy = 'fail_fast' | 'rebase_or_fail' | 'rebase_then_pr' | string;
export type GitAuthMethod = 'none' | 'github_app' | 'pat' | 'ssh_deploy_key' | string;

export interface GitHubRepoSlug {
    owner: string;
    repo: string;
}

export interface GitRemoteInfo {
    name: string;
    url: string;
    protocol: GitRemoteProtocol;
    host: string | null;
    path: string | null;
    hasEmbeddedCredentials: boolean;
    upstreamRef: string | null;
    githubRepo: GitHubRepoSlug | null;
    isGithubCom: boolean;
}

export interface GitSecretPresence {
    githubAppPrivateKeyConfigured: boolean;
    tokenConfigured: boolean;
    sshPrivateKeyConfigured: boolean;
}

export interface GitPushConfigDto {
    enabled: boolean;
    transport?: GitTransport;
    resolvedTransport?: 'local_cli' | 'github_api' | string;
    repository?: string | null;
    branch: string;
    remote: string;
    autoCommit: boolean;
    autoPush: boolean;
    trackMedia: boolean;
    commitTemplate: string;
    batchCommitTemplate: string;
    queueEnabled: boolean;
    dispatchDelaySeconds: number;
    inProcessFallback: boolean;
    pushMode: GitPushMode;
    prBranch: string;
    prBranchPrefix: string;
    prDraft: boolean;
    conflictStrategy: GitConflictStrategy;
    commitCiSkip: boolean;
    authMethod: GitAuthMethod;
    githubAppId: string | null;
    githubInstallationId: string | null;
    githubApiBaseUrl: string | null;
    username: string;
    botName: string | null;
    botEmail: string | null;
    sshKnownHostsPath: string | null;
    secrets: GitSecretPresence;
    authReady: boolean;
}

export interface GitWorkerHealth {
    queueConnection: string;
    isSyncQueue: boolean;
    queuedCount: number;
    oldestQueuedSeconds: number | null;
    workerLikelyIdle: boolean;
    hint: string | null;
}

export interface GitSummaryDto {
    isRepo: boolean;
    enabled: boolean;
    autoCommit: boolean;
    transport?: GitTransport;
    resolvedTransport?: 'local_cli' | 'github_api' | string;
    repository?: string | null;
    branch: string;
    detached: boolean;
    unborn: boolean;
    ahead: number;
    behind: number;
    hasUpstream: boolean;
    changedCount: number;
    lastCommitAt: string | null;
    lastCommitRelative: string | null;
    lastCommitAuthor: string | null;
    syncedLabel: string;
}

export interface GitChangedFileDto {
    path: string;
    dirPath: string;
    fileName: string;
    status: 'added' | 'modified' | 'deleted' | 'renamed';
    statusCode: string;
    category: string;
    categoryLabel: string;
    staged: boolean;
    unstaged: boolean;
    additions: number;
    deletions: number;
    isBinary: boolean;
    byMcp: boolean;
    mcpActor: string | null;
}

export interface DiffLineDto {
    kind: 'context' | 'added' | 'removed';
    oldLine: number | null;
    newLine: number | null;
    content: string;
}

export interface DiffHunkDto {
    header: string;
    oldStart: number;
    oldLines: number;
    newStart: number;
    newLines: number;
    lines: DiffLineDto[];
}

export interface FileDiffDto {
    path: string;
    status: 'added' | 'modified' | 'deleted' | 'renamed';
    statusCode: string;
    isBinary: boolean;
    truncated: boolean;
    additions: number;
    deletions: number;
    hunks: DiffHunkDto[];
    unified: string;
}

export interface GitCommitRowDto {
    hash: string;
    shortHash: string;
    summary: string;
    body: string | null;
    authorName: string;
    authorEmail: string;
    authorInitials: string;
    committedAt: string;
    committedRelative: string;
    isUnpushed: boolean;
    isMcp: boolean;
    changedFiles: string[];
}

export interface GitSyncRunRowDto {
    id: number;
    runId: string;
    trigger: string;
    mode: string;
    status:
        | 'queued'
        | 'running'
        | 'committed'
        | 'pushed'
        | 'pr_opened'
        | 'up_to_date'
        | 'conflict'
        | 'failed'
        | string;
    remote: string;
    branch: string;
    targetBranch: string | null;
    commitHash: string | null;
    shortHash: string | null;
    commitsPushed: number;
    prUrl: string | null;
    prNumber: number | null;
    conflictedFiles: string[];
    triggeredByUserId: number | null;
    triggeredByName: string | null;
    attempts: number;
    durationMs: number | null;
    errorCode: string | null;
    errorMessage: string | null;
    dispatchedAt: string;
    dispatchedRelative: string;
    completedAt: string | null;
    completedRelative: string | null;
    canRetry: boolean;
    retryUrl: string;
}

export interface GitActiveConflictDto {
    runId: string;
    kind: 'rebase_conflict' | 'protected_branch' | 'non_fast_forward' | string;
    branch: string;
    remote: string;
    errorCode: string;
    message: string;
    conflictedFiles: string[];
    canOpenPr: boolean;
    occurredAt: string;
    occurredRelative: string;
    pushBranchUrl: string;
    retryUrl: string;
}

export interface GitCommitterDto {
    name: string;
    email: string;
    initials: string;
}

export interface GitIndexPayload {
    summary: GitSummaryDto;
    changes: GitChangedFileDto[];
    initialDiff?: FileDiffDto | null;
    commits?: GitCommitRowDto[];
    suggestedCommitMessage: string;
    committer: GitCommitterDto;
    canCommit: boolean;
    canPush?: boolean;
    canManageGit?: boolean;
    remote?: GitRemoteInfo | null;
    remotes?: GitRemoteInfo[];
    pushConfig?: GitPushConfigDto;
    workerHealth?: GitWorkerHealth;
    pendingMutationsCount?: number;
    activeConflict?: GitActiveConflictDto | null;
    syncRuns?: GitSyncRunRowDto[];
    commitUrl: string;
    diffUrl: string;
    pushUrl?: string;
    fetchUrl?: string;
    conflictPushBranchUrl?: string;
    testConnectionUrl?: string;
    gitSettingsUrl?: string;
}

export interface GitHubConnectionInfo {
    fullName: string;
    defaultBranch: string;
    private: boolean;
    canPush: boolean;
    htmlUrl: string;
}

export interface RemoteConnectionTestResult {
    ok: boolean;
    remote: string;
    remoteUrl: string;
    protocol: GitRemoteProtocol;
    authMethod: string;
    branchExistsOnRemote: boolean;
    github: GitHubConnectionInfo | null;
    message: string;
}

export interface GitSettingsLastSavedDto {
    dateLabel: string;
    relativeLabel: string;
    actor: string;
    commitHash?: string | null;
}

export interface SettingsGitPayload {
    gitSettings: GitPushConfigDto;
    remote: GitRemoteInfo | null;
    remotes: GitRemoteInfo[];
    summary: GitSummaryDto;
    workerHealth: GitWorkerHealth;
    lastSaved: GitSettingsLastSavedDto | null;
    configPath: string;
    saveUrl: string;
    testConnectionUrl: string;
    gitUrl: string;
    settingsUrl: string;
    aiSettingsUrl: string;
    tokensUrl: string;
}
