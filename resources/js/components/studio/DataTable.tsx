import * as React from 'react';
import {
    columnVisibilityFeature,
    rowSelectionFeature,
    rowSortingFeature,
    tableFeatures,
    useTable,
    type ColumnDef,
    type ColumnVisibilityState,
    type RowData,
    type RowSelectionState,
    type SortingState,
} from '@tanstack/react-table';
import { ArrowDown, ArrowUp, ChevronLeft, ChevronRight, Columns3, X } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
    DropdownMenu,
    DropdownMenuCheckboxItem,
    DropdownMenuContent,
    DropdownMenuLabel,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import {
    Table,
    TableBody,
    TableCell,
    TableHead,
    TableHeader,
    TableRow,
} from '@/components/ui/table';
import { cn } from '@/lib/utils';

export const studioTableFeatures = tableFeatures({
    rowSelectionFeature,
    columnVisibilityFeature,
    rowSortingFeature,
});

export type StudioTableFeatures = typeof studioTableFeatures;
export type StudioColumnDef<TData extends RowData, TValue = unknown> = ColumnDef<
    StudioTableFeatures,
    TData,
    TValue
>;

export interface DataTablePagination {
    total: number;
    page: number;
    perPage: number;
    totalPages: number;
    hasPrev: boolean;
    hasNext: boolean;
    onPageChange: (page: number) => void;
}

export interface DataTableSort {
    column: string;
    dir: 'asc' | 'desc';
    onChange: (column: string, dir: 'asc' | 'desc') => void;
}

export interface DataTableProps<TData extends RowData> {
    data: TData[];
    columns: StudioColumnDef<TData, unknown>[];
    getRowId: (row: TData) => string;
    selectable?: boolean;
    rowSelection?: RowSelectionState;
    onRowSelectionChange?: (next: RowSelectionState) => void;
    sort?: DataTableSort;
    pagination?: DataTablePagination;
    /** Optional render function for `<1024px` stacked mobile rows (Paraframe `frame:mnb9dpq99o`). */
    renderMobileRow?: (row: TData, isSelected: boolean, toggleSelected: () => void) => React.ReactNode;
    /** Rendered inside the table body below the header when `data.length === 0` (`frame:t4xyd8cb6u`). */
    emptyState?: React.ReactNode;
    /** Rendered inside the sticky dark floating bulk bar (`z-[35]`) when `selectedCount > 0`. */
    renderBulkActions?: (selectedRows: TData[], clearSelection: () => void) => React.ReactNode;
    /** Optional callback exposing the Columns visibility dropdown button so pages can place it in their toolbar. */
    showColumnToggle?: boolean;
    columnVisibility?: ColumnVisibilityState;
    onColumnVisibilityChange?: (next: ColumnVisibilityState) => void;
    /** Optional column header alignment overrides keyed by column ID. */
    columnClassNames?: Record<string, { head?: string; cell?: string }>;
    /** Set of column IDs that trigger server sorting when their header is clicked. */
    sortableColumnIds?: string[];
    onRowClick?: (row: TData) => void;
    className?: string;
}

/**
 * Reusable compact 36px Control Panel data grid powered by `@tanstack/react-table` v9 (`T4.5`).
 *
 * Matches Paraframe `frame:h1pbrhercc`, `frame:0xc39yyjq9`, `frame:t4xyd8cb6u`, `frame:mnb9dpq99o`,
 * and `frame:783sqr249r`:
 * - `36px` (`--row-height-compact`) desktop rows with `tabular-nums`
 * - Checkbox selection with indeterminate header state and `--bg-row-selected` tint
 * - Sticky bottom floating bulk-action bar (`z-[35]`) using Layer 2/3 tokens
 * - Stacked responsive mobile rows below `1024px` (`lg:hidden`)
 */
export function DataTable<TData extends RowData>({
    data,
    columns,
    getRowId,
    selectable = true,
    rowSelection: controlledSelection,
    onRowSelectionChange,
    sort,
    pagination,
    renderMobileRow,
    emptyState,
    renderBulkActions,
    columnVisibility: controlledVisibility,
    onColumnVisibilityChange,
    columnClassNames = {},
    sortableColumnIds = [],
    onRowClick,
    className,
}: DataTableProps<TData>) {
    const [internalSelection, setInternalSelection] = React.useState<RowSelectionState>({});
    const [internalVisibility, setInternalVisibility] = React.useState<ColumnVisibilityState>({});

    const rowSelection = controlledSelection ?? internalSelection;
    const setRowSelection = onRowSelectionChange ?? setInternalSelection;
    const columnVisibility = controlledVisibility ?? internalVisibility;
    const setColumnVisibility = onColumnVisibilityChange ?? setInternalVisibility;

    const sortingState: SortingState = React.useMemo(
        () => (sort ? [{ id: sort.column, desc: sort.dir === 'desc' }] : []),
        [sort],
    );

    const effectiveColumns = React.useMemo<StudioColumnDef<TData, unknown>[]>(() => {
        if (!selectable) {
            return columns;
        }
        const selectColumn: StudioColumnDef<TData, unknown> = {
            id: '_select',
            enableHiding: false,
            enableSorting: false,
            header: ({ table }) => {
                const allSelected = table.getIsAllRowsSelected();
                const someSelected = table.getIsSomeRowsSelected();
                return (
                    <Checkbox
                        aria-label="Select all rows"
                        checked={allSelected ? true : someSelected ? 'indeterminate' : false}
                        onCheckedChange={(checked) => {
                            table.toggleAllRowsSelected(Boolean(checked));
                        }}
                    />
                );
            },
            cell: ({ row }) => (
                <div
                    onClick={(event) => event.stopPropagation()}
                    className="flex items-center"
                >
                    <Checkbox
                        aria-label={`Select row ${row.id}`}
                        checked={row.getIsSelected()}
                        onCheckedChange={(checked) => {
                            row.toggleSelected(Boolean(checked));
                        }}
                    />
                </div>
            ),
        };
        return [selectColumn, ...columns];
    }, [columns, selectable]);

    const table = useTable<StudioTableFeatures, TData>({
        features: studioTableFeatures,
        data,
        columns: effectiveColumns,
        getRowId,
        manualSorting: true,
        enableRowSelection: selectable,
        state: {
            rowSelection,
            columnVisibility,
            sorting: sortingState,
        },
        onRowSelectionChange: (updater) => {
            const next = typeof updater === 'function' ? updater(rowSelection) : updater;
            setRowSelection(next);
        },
        onColumnVisibilityChange: (updater) => {
            const next = typeof updater === 'function' ? updater(columnVisibility) : updater;
            setColumnVisibility(next);
        },
        onSortingChange: (updater) => {
            if (!sort) return;
            const next = typeof updater === 'function' ? updater(sortingState) : updater;
            if (next.length > 0) {
                sort.onChange(next[0].id, next[0].desc ? 'desc' : 'asc');
            }
        },
    });

    const rows = table.getRowModel().rows;
    const selectedRows = React.useMemo(
        () => data.filter((item) => Boolean(rowSelection[getRowId(item)])),
        [data, rowSelection, getRowId],
    );
    const selectedCount = selectedRows.length;

    const clearSelection = React.useCallback(() => {
        setRowSelection({});
    }, [setRowSelection]);

    const toggleHeaderSort = (columnId: string) => {
        if (!sort || !sortableColumnIds.includes(columnId)) return;
        const isCurrent = sort.column === columnId;
        const nextDir: 'asc' | 'desc' = isCurrent && sort.dir === 'desc' ? 'asc' : 'desc';
        sort.onChange(columnId, nextDir);
    };

    const startIndex =
        pagination && pagination.total > 0
            ? (pagination.page - 1) * pagination.perPage + 1
            : 0;
    const endIndex =
        pagination && pagination.total > 0
            ? Math.min(pagination.page * pagination.perPage, pagination.total)
            : 0;

    return (
        <div className={cn('relative', className)}>
            {/* Desktop Table (`>= 1024px`) */}
            <div
                className={cn(
                    'overflow-hidden rounded-md border border-border bg-surface',
                    renderMobileRow && 'hidden lg:block',
                )}
            >
                <Table>
                    <TableHeader>
                        {table.getHeaderGroups().map((headerGroup) => (
                            <TableRow key={headerGroup.id} className="hover:bg-transparent">
                                {headerGroup.headers.map((header) => {
                                    const colId = header.column.id;
                                    const isSortable =
                                        Boolean(sort) && sortableColumnIds.includes(colId);
                                    const isActiveSort = sort?.column === colId;
                                    const headClass = columnClassNames[colId]?.head;

                                    return (
                                        <TableHead
                                            key={header.id}
                                            className={cn(
                                                colId === '_select' && 'w-10 pr-0',
                                                headClass,
                                            )}
                                        >
                                            {header.isPlaceholder ? null : isSortable ? (
                                                <button
                                                    type="button"
                                                    onClick={() => toggleHeaderSort(colId)}
                                                    className={cn(
                                                        'inline-flex items-center gap-1 uppercase tracking-[0.6px] transition-colors hover:text-ink cursor-pointer',
                                                        isActiveSort && 'text-ink',
                                                    )}
                                                >
                                                    <table.FlexRender header={header} />
                                                    {isActiveSort &&
                                                        (sort?.dir === 'asc' ? (
                                                            <ArrowUp
                                                                className="h-3 w-3 shrink-0"
                                                                strokeWidth={2}
                                                                aria-hidden="true"
                                                            />
                                                        ) : (
                                                            <ArrowDown
                                                                className="h-3 w-3 shrink-0"
                                                                strokeWidth={2}
                                                                aria-hidden="true"
                                                            />
                                                        ))}
                                                </button>
                                            ) : (
                                                <table.FlexRender header={header} />
                                            )}
                                        </TableHead>
                                    );
                                })}
                            </TableRow>
                        ))}
                    </TableHeader>
                    <TableBody>
                        {rows.length > 0 ? (
                            rows.map((row) => (
                                <TableRow
                                    key={row.id}
                                    data-state={row.getIsSelected() ? 'selected' : undefined}
                                    onClick={
                                        onRowClick ? () => onRowClick(row.original) : undefined
                                    }
                                    className={cn(onRowClick && 'cursor-pointer')}
                                >
                                    {row.getVisibleCells().map((cell) => {
                                        const colId = cell.column.id;
                                        const cellClass = columnClassNames[colId]?.cell;
                                        return (
                                            <TableCell
                                                key={cell.id}
                                                className={cn(
                                                    colId === '_select' && 'w-10 pr-0',
                                                    cellClass,
                                                )}
                                            >
                                                <table.FlexRender cell={cell} />
                                            </TableCell>
                                        );
                                    })}
                                </TableRow>
                            ))
                        ) : (
                            <TableRow className="hover:bg-transparent">
                                <TableCell
                                    colSpan={table.getVisibleLeafColumns().length}
                                    className="h-auto p-0"
                                >
                                    {emptyState ?? (
                                        <div className="py-16 text-center text-sm text-ink-muted">
                                            No items found.
                                        </div>
                                    )}
                                </TableCell>
                            </TableRow>
                        )}
                    </TableBody>
                </Table>
            </div>

            {/* Mobile Stacked Rows (`< 1024px`, matching Paraframe `frame:mnb9dpq99o`) */}
            {renderMobileRow && (
                <div className="divide-y divide-border-row overflow-hidden rounded-md border border-border bg-surface lg:hidden">
                    {data.length > 0 ? (
                        data.map((item) => {
                            const id = getRowId(item);
                            const isSelected = Boolean(rowSelection[id]);
                            const toggle = () => {
                                const next = { ...rowSelection };
                                if (next[id]) {
                                    delete next[id];
                                } else {
                                    next[id] = true;
                                }
                                setRowSelection(next);
                            };
                            return (
                                <React.Fragment key={id}>
                                    {renderMobileRow(item, isSelected, toggle)}
                                </React.Fragment>
                            );
                        })
                    ) : (
                        <div>{emptyState}</div>
                    )}
                </div>
            )}

            {/* Pagination Footer (only shown when results exist, matching `frame:h1pbrhercc` vs `frame:t4xyd8cb6u`) */}
            {pagination && pagination.total > 0 && (
                <div className="mt-3 flex flex-wrap items-center justify-between gap-3 px-0.5 text-xs text-ink-muted tabular-nums">
                    <div>
                        Showing {startIndex}–{endIndex} of {pagination.total}
                    </div>
                    <div className="flex items-center gap-2">
                        <span>
                            Page {pagination.page} of {Math.max(1, pagination.totalPages)}
                        </span>
                        {pagination.totalPages > 1 && (
                            <div className="flex items-center gap-1">
                                <Button
                                    type="button"
                                    variant="outline"
                                    size="icon-sm"
                                    disabled={!pagination.hasPrev}
                                    onClick={() => pagination.onPageChange(pagination.page - 1)}
                                    aria-label="Previous page"
                                >
                                    <ChevronLeft className="h-3.5 w-3.5" aria-hidden="true" />
                                </Button>
                                <Button
                                    type="button"
                                    variant="outline"
                                    size="icon-sm"
                                    disabled={!pagination.hasNext}
                                    onClick={() => pagination.onPageChange(pagination.page + 1)}
                                    aria-label="Next page"
                                >
                                    <ChevronRight className="h-3.5 w-3.5" aria-hidden="true" />
                                </Button>
                            </div>
                        )}
                    </div>
                </div>
            )}

            {/* Floating Bottom Bulk-Action Bar (`z-[35]`, Paraframe `frame:h1pbrhercc` & `frame:0xc39yyjq9`) */}
            {selectable && selectedCount > 0 && renderBulkActions && (
                <div
                    role="region"
                    aria-label="Bulk actions"
                    className="sticky bottom-5 z-[35] mx-auto mt-4 flex w-fit max-w-full flex-wrap items-center gap-2 rounded-lg border border-floating-bar-border bg-floating-bar px-3 py-2 text-[13px] text-floating-bar-ink shadow-dialog"
                >
                    <button
                        type="button"
                        onClick={clearSelection}
                        aria-label="Clear selection"
                        className="inline-flex h-6 w-6 items-center justify-center rounded-sm text-floating-bar-muted transition-colors hover:bg-surface/10 hover:text-floating-bar-ink cursor-pointer"
                    >
                        <X className="h-3.5 w-3.5" strokeWidth={2} aria-hidden="true" />
                    </button>
                    <span className="pr-1 font-medium tabular-nums">
                        {selectedCount} selected
                    </span>
                    <span className="h-4 w-px bg-floating-bar-border" aria-hidden="true" />
                    {renderBulkActions(selectedRows, clearSelection)}
                </div>
            )}
        </div>
    );
}

export interface DataTableColumnsMenuProps {
    columns: Array<{ id: string; label: string }>;
    visibility: ColumnVisibilityState;
    onVisibilityChange: (next: ColumnVisibilityState) => void;
}

/**
 * Toolbar `Columns` visibility dropdown matching Paraframe `frame:h1pbrhercc`.
 */
export function DataTableColumnsMenu({
    columns,
    visibility,
    onVisibilityChange,
}: DataTableColumnsMenuProps) {
    return (
        <DropdownMenu>
            <DropdownMenuTrigger asChild>
                <Button type="button" variant="outline" size="sm" className="gap-1.5 text-ink-secondary">
                    <Columns3 className="h-3.5 w-3.5 text-ink-muted" strokeWidth={1.75} aria-hidden="true" />
                    <span>Columns</span>
                </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="w-44">
                <DropdownMenuLabel>Toggle columns</DropdownMenuLabel>
                <DropdownMenuSeparator />
                {columns.map((col) => {
                    const visible = visibility[col.id] !== false;
                    return (
                        <DropdownMenuCheckboxItem
                            key={col.id}
                            checked={visible}
                            onCheckedChange={(checked) => {
                                onVisibilityChange({
                                    ...visibility,
                                    [col.id]: Boolean(checked),
                                });
                            }}
                        >
                            {col.label}
                        </DropdownMenuCheckboxItem>
                    );
                })}
            </DropdownMenuContent>
        </DropdownMenu>
    );
}
