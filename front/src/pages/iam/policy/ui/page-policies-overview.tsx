import { Link } from 'react-router'
import { useTranslation } from 'react-i18next'
import { Plus } from 'lucide-react'
import { DataView, PageShell, Segmented, StatusDot } from '@/components/kit'
import type { CardSpec, Column, ViewMode } from '@/components/kit'
import { Button } from '@/components/kit/button'
import { SearchInput } from '@/components/kit/SearchInput'
import { Switch } from '@/components/ui/switch'
import type { Schemas } from '@/api/api.client'
import { useLayoutTier } from '@/hooks/use-media-query'
import { tokens } from '@/styles/style-tokens'
import type { PolicyEffect } from '../policy-effect'
import type { PolicyFilter } from '../policy-filter'
import { EffectStatus } from './effect-status'

export interface PolicyRow {
  policy: Schemas.PolicyResponse
  effect: PolicyEffect | undefined
}

export interface PagePoliciesOverviewProps {
  rows: PolicyRow[]
  counts: Record<PolicyFilter, number>
  isLoading: boolean
  loadError?: string
  search: string
  filter: PolicyFilter
  answering: boolean | undefined
  onSearchChange: (value: string) => void
  onFilterChange: (filter: PolicyFilter) => void
  onAnsweringChange: (answering: boolean) => void
  policyHref: (policy: Schemas.PolicyResponse) => string
  createHref: string
}

export default function PagePoliciesOverview({
  rows,
  counts,
  isLoading,
  loadError,
  search,
  filter,
  answering,
  onSearchChange,
  onFilterChange,
  onAnsweringChange,
  policyHref,
  createHref,
}: PagePoliciesOverviewProps) {
  const { t } = useTranslation('policy')
  const view: ViewMode = useLayoutTier() === 'phone' ? 'cards' : 'list'

  const origin = (policy: Schemas.PolicyResponse) => {
    if (policy.managed_by) return t('origin.managed', { manager: policy.managed_by })
    return policy.body.type === 'linked' ? t('origin.template') : t('origin.written')
  }

  const status = (policy: Schemas.PolicyResponse) => (
    <span className='inline-flex items-center gap-[7px] whitespace-nowrap text-[13px]'>
      <StatusDot on={policy.enabled} />
      {policy.enabled ? t('status.enabled') : t('status.disabled')}
    </span>
  )

  const columns: Column<PolicyRow>[] = [
    {
      key: 'name',
      header: t('list.columns.name'),
      render: ({ policy }) => (
        <span className='flex min-w-0 flex-col'>
          <span className='font-mono-ui text-[13px]'>{policy.name}</span>
          {policy.description && (
            <span className='text-[12.5px] font-normal text-neutral-500 dark:text-neutral-400'>
              {policy.description}
            </span>
          )}
        </span>
      ),
      sortValue: ({ policy }) => policy.name,
    },
    {
      key: 'effect',
      header: t('list.columns.effect'),
      render: ({ effect }) => <EffectStatus effect={effect} />,
      sortValue: ({ effect }) => effect ?? '',
    },
    {
      key: 'origin',
      header: t('list.columns.origin'),
      render: ({ policy }) => (
        <span className='text-neutral-600 dark:text-neutral-400'>{origin(policy)}</span>
      ),
    },
    {
      key: 'status',
      header: t('list.columns.status'),
      render: ({ policy }) => status(policy),
      sortValue: ({ policy }) => Number(policy.enabled),
    },
  ]

  const card: CardSpec<PolicyRow> = {
    title: ({ policy }) => policy.name,
    subtitle: ({ policy }) => policy.description ?? origin(policy),
    badges: ({ policy, effect }) => (
      <>
        <EffectStatus effect={effect} />
        {status(policy)}
      </>
    ),
  }

  const createButton = (
    <Button asChild>
      <Link to={createHref}>
        <Plus /> {t('list.create')}
      </Link>
    </Button>
  )

  const narrowed = search.trim() !== '' || filter !== 'all'

  return (
    <PageShell>
      <div className={`flex flex-wrap items-start justify-between gap-3 ${tokens.header.spacing}`}>
        <div className='min-w-0'>
          <h1 className={tokens.header.title}>{t('title')}</h1>
          <p className='mt-[7px] text-[15px] text-neutral-500 dark:text-neutral-400'>
            {t('description')}
          </p>
        </div>
        {createButton}
      </div>

      <div className='space-y-5'>
        <label className='flex cursor-pointer items-center gap-4 rounded-lg border border-fk-line bg-fk-surface px-4 py-3'>
          <span className='min-w-0 flex-1'>
            <span className='block text-[14.5px] font-medium'>{t('state.label')}</span>
            <span className='mt-px block text-xs text-neutral-500 dark:text-neutral-400'>
              {answering ? t('state.on') : t('state.off')}
            </span>
          </span>
          <Switch
            checked={answering ?? false}
            disabled={answering === undefined}
            onCheckedChange={onAnsweringChange}
          />
        </label>

        <div className='flex flex-wrap items-center gap-3'>
          <SearchInput
            value={search}
            onChange={onSearchChange}
            placeholder={t('list.search_placeholder')}
          />
          <Segmented
            value={filter}
            onChange={(key) => onFilterChange(key as PolicyFilter)}
            items={[
              { key: 'all', label: t('list.filters.all', { count: counts.all }) },
              { key: 'permit', label: t('list.filters.permit', { count: counts.permit }) },
              { key: 'forbid', label: t('list.filters.forbid', { count: counts.forbid }) },
              { key: 'disabled', label: t('list.filters.disabled', { count: counts.disabled }) },
            ]}
          />
        </div>

        {loadError ? (
          <p role='alert' className='text-sm text-fk-danger'>
            {loadError}
          </p>
        ) : (
          <DataView
            rows={rows}
            columns={columns}
            card={card}
            getKey={({ policy }) => policy.id}
            getHref={({ policy }) => policyHref(policy)}
            view={view}
            loading={isLoading}
            emptyLabel={narrowed ? t('list.no_match') : t('list.empty.label')}
            emptyHint={narrowed ? undefined : t('list.empty.hint')}
            emptyAction={narrowed ? undefined : createButton}
          />
        )}

        <p className='rounded-lg bg-fk-tile px-[18px] py-3.5 text-sm text-neutral-600 dark:bg-fk-raised dark:text-neutral-300'>
          <strong className='font-semibold text-fk-ink'>{t('decision.title')}</strong>{' '}
          {t('decision.body')}
        </p>
      </div>
    </PageShell>
  )
}
