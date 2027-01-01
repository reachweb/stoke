import type {
    FieldType,
    HydratedRelations,
    PresentationItemDef,
    ResolvedBlueprintDef,
} from '@/types/blueprint';

export interface BlueprintListRowDto {
    key: string;
    handle: string;
    namespace: string;
    category: 'collection' | 'taxonomy' | 'global' | 'other' | string;
    groupLabel: string;
    title: string;
    description?: string | null;
    icon?: string | null;
    color?: string | null;
    fieldCount: number;
    sectionCount: number;
    importCount: number;
    entryCount: number;
    sourcePath: string;
    editUrl: string;
}

export interface ReusableSchemaRowDto {
    key: string;
    kind: 'fieldset' | 'block' | string;
    handle: string;
    title: string;
    description?: string | null;
    icon?: string | null;
    color?: string | null;
    fieldCount: number;
    usedByCount: number;
    sourcePath: string;
    editUrl: string;
}

export interface BlueprintNamespaceOptionDto {
    value: string;
    label: string;
    category: string;
}

export interface BlueprintsIndexPayload {
    blueprints: BlueprintListRowDto[];
    fieldsets: ReusableSchemaRowDto[];
    blocks: ReusableSchemaRowDto[];
    namespaces: BlueprintNamespaceOptionDto[];
    filters: {
        q: string;
        kind: string;
    };
    counts: {
        blueprints: number;
        fieldsets: number;
        blocks: number;
        total: number;
    };
    createUrl: string;
}

export interface FieldTypeCatalogItemDto {
    value: FieldType;
    label: string;
    group: string;
    description: string;
}

export interface EditableFieldImportEntry {
    import: string;
    prefix?: string | null;
}

export interface EditableInlineFieldEntry {
    handle: string;
    display: string;
    type: FieldType;
    instructions?: string | null;
    required?: boolean;
    localizable?: boolean;
    width?: 25 | 33 | 50 | 66 | 75 | 100 | number;
    default?: unknown;
    validate?: unknown[];
    show_when?: Record<string, unknown> | null;
    hide_when?: Record<string, unknown> | null;
    config?: Record<string, unknown>;
}

export type EditableBlueprintFieldEntry =
    | EditableFieldImportEntry
    | EditableInlineFieldEntry
    | PresentationItemDef;

export function isImportFieldEntry(
    entry: EditableBlueprintFieldEntry,
): entry is EditableFieldImportEntry {
    return typeof (entry as EditableFieldImportEntry).import === 'string';
}

export function isSchemaPresentationEntry(
    entry: EditableBlueprintFieldEntry,
): entry is PresentationItemDef {
    return typeof (entry as PresentationItemDef).presentation === 'string';
}

export interface EditableSectionDto {
    key: string;
    display: string;
    placement: 'main' | 'sidebar' | string;
    fields: EditableBlueprintFieldEntry[];
}

export interface EditableSchemaDocDto {
    kind: 'blueprint' | 'block' | 'fieldset' | string;
    key: string;
    handle: string;
    namespace: string;
    title: string;
    description?: string | null;
    icon?: string | null;
    color?: string | null;
    sections: EditableSectionDto[];
    sourcePath: string;
    etag?: string | null;
}

export interface SchemaCatalogOptionDto {
    handle: string;
    title: string;
    description?: string | null;
    icon?: string | null;
    fieldCount: number;
}

export interface BlueprintEditPayload {
    schema: EditableSchemaDocDto;
    yamlPreview: string;
    jsonSchema: Record<string, unknown>;
    usedByCount: number;
    fieldTypes: FieldTypeCatalogItemDto[];
    fieldsets: SchemaCatalogOptionDto[];
    blocks: SchemaCatalogOptionDto[];
    collections: SchemaCatalogOptionDto[];
    taxonomies: SchemaCatalogOptionDto[];
    disks: string[];
    colorPresets: string[];
    saveUrl: string;
    previewUrl: string;
    indexUrl: string;
}

export interface GlobalNavItemDto {
    handle: string;
    title: string;
    editUrl: string;
}

export interface GlobalLocaleDto {
    site: string;
    locale: string;
    code: string;
    name: string;
    isDefault: boolean;
    isCurrent: boolean;
    exists: boolean;
    editUrl: string;
}

export interface GlobalEditorMetaDto {
    handle: string;
    title: string;
    site: string;
    blueprint: string;
    sourcePath: string;
    updatedAt?: string | null;
    etag?: string | null;
    data: Record<string, unknown>;
    saveUrl: string;
    blueprintEditUrl?: string | null;
}

export interface GlobalsEditPayload {
    empty?: boolean;
    blueprintsUrl?: string;
    global?: GlobalEditorMetaDto;
    blueprint?: ResolvedBlueprintDef;
    jsonSchema?: Record<string, unknown>;
    locales?: GlobalLocaleDto[];
    globalsNav: GlobalNavItemDto[];
    hydratedRelations?: HydratedRelations;
    colorPresets?: string[];
    canEdit?: boolean;
}

export interface SettingsBrandDto {
    name: string;
    accentHex: string;
    cpPrefix: string;
    accentPresets: string[];
}

export interface SettingsSiteDto {
    handle: string;
    name: string;
    locale: string;
    ogLocale?: string | null;
    urlPrefix: string;
    url?: string | null;
    domain: string;
    isDefault: boolean;
    fallbackSite?: string | null;
}

export interface SettingsPresetDto {
    name: string;
    width?: number | null;
    height?: number | null;
    fit: string;
    quality: number;
    format: string;
}

export interface SettingsUserRowDto {
    id: number;
    name: string;
    email: string;
    initials: string;
    isSuperAdmin: boolean;
    roles: string[];
}

export interface SettingsRoleRowDto {
    id: number;
    handle: string;
    title: string;
    permissions: string[];
}

export interface ValidationDiagnosticDto {
    severity: 'error' | 'warning' | string;
    category: string;
    file: string;
    fieldPath?: string | null;
    rule: string;
    message: string;
    fixHint: string;
}

export interface SettingsIndexPayload {
    brand: SettingsBrandDto;
    sites: SettingsSiteDto[];
    media: {
        maxUploadBytes: number;
        maxUploadLabel: string;
        maxWidth: number;
        maxHeight: number;
        allowedMimeTypes: string[];
        presets: SettingsPresetDto[];
    };
    git: {
        enabled: boolean;
        branch: string;
        autoCommit: boolean;
        trackMedia?: boolean;
        commitTemplate: string;
    };
    mcp: {
        enabled: boolean;
        httpPath: string;
        draftOnlyPolicy: boolean;
        rateLimitPerMinute: number;
        activeTokenCount: number;
    };
    users: SettingsUserRowDto[];
    roles: SettingsRoleRowDto[];
    maintenance: {
        entriesCount: number;
        termsCount: number;
        blueprintsCount: number;
        globalsCount: number;
        assetsCount: number;
        configPath: string;
        validateUrl: string;
        reindexUrl: string;
    };
    saveUrl: string;
    gitSettingsUrl?: string;
}
