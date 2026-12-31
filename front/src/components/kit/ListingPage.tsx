import { useState, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { LayoutGrid, List } from 'lucide-react'
import { Button } from '@/components/kit/button'
import type { ChartTone } from './charts'
import { MetricsBand } from './MetricsBand'
import { DataView, type CardSpec, type Column, type ViewMode } from './DataView'
import { PageShell } from './page-shell'
import { ListingToolbar } from './ListingToolbar'
import type { TileFilter } from './metric-tile-filter'
import { PaginationBar } from './PaginationBar'
import type { PaginationMetadata } from './listing-query-state'
import type { PagedListing } from './use-paged-listing'
import { cn } from '@/lib/utils'
import { tokens } from '@/styles/style-tokens'
import { useLayoutTier } from '@/hooks/use-media-query'

export interface ListingMetric {
  key: string
  label: string
  value: number | string
  hint?: string
  delta?: number
  series?: (number | null)[]
  tone?: ChartTone
  filter?: TileFilter
}

type ListingAlertAction =
  | { action: string; onAction: () => void }
  | { action?: never; onAction?: never }

export type ListingAlert = {
  tone: 'warn' | 'error' | 'ok'
  title: string
  detail?: string
} & ListingAlertAction

export interface ListingPageProps<T> {
  title: string
  description?: string
  actions?: ReactNode
  metrics?: ListingMetric[]
  alerts?: ListingAlert[]
  insights?: ReactNode
  paged: {
    listing: PagedListing
    pagination: PaginationMetadata | undefined
    search?: { placeholder: string }
  }
  searchScopeHint?: string
  rows: T[]
  columns: Column<T>[]
  card: CardSpec<T>
  getKey: (row: T) => string
  getHref?: (row: T) => string
  aggregates?: Partial<Record<string, ReactNode>>
  emptyLabel?: string
  emptyHint?: string
  emptyAction?: ReactNode
  defaultView?: ViewMode
  loading?: boolean
}

const VIEW_MODES = [
  ['list', List],
  ['cards', LayoutGrid],
] as const

const toneDots = {
  ok: 'bg-fk-success-dot',
  warn: 'bg-fk-amber-dot',
  error: 'bg-fk-danger-dot',
} as const

export function ListingPage<T>({
  title,
  description,
  actions,
  metrics,
  alerts,
  insights,
  paged,
  searchScopeHint,
  rows,
  columns,
  card,
  getKey,
  getHref,
  aggregates,
  emptyLabel,
  emptyHint,
  emptyAction,
  defaultView = 'list',
  loading = false,
}: ListingPageProps<T>) {
  const { t } = useTranslation()
  const [view, setView] = useState<ViewMode>(defaultView)
  const tier = useLayoutTier()
  const effectiveView = tier === 'phone' ? 'cards' : view

  const narrowed = Object.values(paged.listing.state.filters).some(Boolean)
  const filteredOut = narrowed && rows.length === 0

  const entryCount =
    paged.pagination && t('data_view.entry_count', { count: paged.pagination.total })

  return (
    <PageShell>
      <div
        className={cn(
          'flex flex-wrap items-start justify-between gap-3',
          tokens.header.spacing
        )}
      >
        <div className='min-w-0'>
          <h1 className={tokens.header.title}>{title}</h1>
          {description && (
            <p className='mt-[7px] text-[15px] text-neutral-500 dark:text-neutral-400'>{description}</p>
          )}
        </div>
        {actions && <div className='flex shrink-0 gap-2'>{actions}</div>}
      </div>

      <div className={tokens.page.sectionGap}>
        {alerts && alerts.length > 0 && (
          <ul className='divide-y divide-fk-line border-y border-fk-line'>
            {alerts.map((a) => (
              <li
                key={a.title}
                className='flex flex-wrap items-center gap-x-3 gap-y-2 py-3 sm:flex-nowrap'
              >
                <span
                  aria-hidden
                  className={cn('size-2 shrink-0 rounded-full', toneDots[a.tone])}
                />
                <div className='min-w-0 flex-1'>
                  <p className='text-[14.5px] font-medium text-neutral-900 dark:text-neutral-100'>
                    {a.title}
                  </p>
                  {a.detail && (
                    <p className='text-[13px] text-neutral-500 dark:text-neutral-400'>{a.detail}</p>
                  )}
                </div>
                {a.action && (
                  <Button
                    variant='secondary'
                    size='sm'
                    className='ml-5 sm:ml-0'
                    onClick={a.onAction}
                  >
                    {a.action}
                  </Button>
                )}
              </li>
            ))}
          </ul>
        )}

        <MetricsBand
          metrics={metrics ?? []}
          filtering={{ filters: paged.listing.state.filters, onChange: paged.listing.setFilters }}
        />

        {insights}

        <ListingToolbar
          listing={paged.listing}
          columns={columns}
          search={paged.search}
          trailing={
            <>
              {!paged.search && <div className='flex-1' />}
              {tokens.toolbar.showViewToggle && tier !== 'phone' && (
                <div className='flex rounded-md border border-fk-line p-0.5'>
                  {VIEW_MODES.map(([mode, Icon]) => (
                    <button
                      key={mode}
                      type='button'
                      onClick={() => setView(mode)}
                      aria-label={t(`data_view.view_mode.${mode}`)}
                      aria-pressed={view === mode}
                      className={cn(
                        'grid size-6 cursor-pointer place-items-center rounded transition-colors',
                        view === mode
                          ? 'bg-fk-primary-soft text-fk-primary-text'
                          : 'text-neutral-400 hover:text-neutral-700 dark:text-neutral-500 dark:hover:text-neutral-300'
                      )}
                    >
                      <Icon className='size-3.5' />
                    </button>
                  ))}
                </div>
              )}
            </>
          }
        />

        {searchScopeHint && (
          <p className='-mt-1 text-xs text-neutral-400 dark:text-neutral-500'>{searchScopeHint}</p>
        )}

        <DataView
          listing={paged.listing}
          rows={rows}
          columns={columns}
          card={card}
          getKey={getKey}
          getHref={getHref}
          view={effectiveView}
          loading={loading}
          aggregates={aggregates}
          sort={paged.listing.state.sort}
          onSortChange={paged.listing.setSort}
          emptyLabel={filteredOut ? t('data_view.no_match') : emptyLabel}
          emptyHint={filteredOut ? t('data_view.no_match_server_hint') : emptyHint}
          emptyAction={
            filteredOut ? (
              <div className='flex flex-wrap items-center justify-center gap-2'>
                <Button variant='outline' onClick={() => paged.listing.clearFilters()}>
                  {t('data_view.clear_filter')}
                </Button>
                {emptyAction}
              </div>
            ) : (
              emptyAction
            )
          }
        />

        {paged.pagination && (
          <PaginationBar pagination={paged.pagination} onPageChange={paged.listing.setPage} />
        )}

        {!loading && rows.length > 0 && entryCount && (
          <p className='tnum text-xs text-neutral-400 dark:text-neutral-500'>{entryCount}</p>
        )}
      </div>
    </PageShell>
  )
}
