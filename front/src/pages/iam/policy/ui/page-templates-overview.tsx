import { Link } from 'react-router'
import { useTranslation } from 'react-i18next'
import { Plus } from 'lucide-react'
import { DataView, PageShell } from '@/components/kit'
import type { CardSpec, Column, ViewMode } from '@/components/kit'
import { Button } from '@/components/kit/button'
import { SearchInput } from '@/components/kit/SearchInput'
import type { Schemas } from '@/api/api.client'
import { useLayoutTier } from '@/hooks/use-media-query'
import type { PolicyEffect } from '../policy-effect'
import type { TemplateSlot } from '../template-slots'
import { EffectStatus } from './effect-status'
import { PoliciesHeader } from './policies-header'

export interface TemplateRow {
  template: Schemas.TemplateResponse
  effect: PolicyEffect | undefined
  slots: TemplateSlot[]
  policyCount: number
}

export interface PageTemplatesOverviewProps {
  rows: TemplateRow[]
  isLoading: boolean
  loadError?: string
  search: string
  onSearchChange: (value: string) => void
  templateHref: (template: Schemas.TemplateResponse) => string
  createHref: string
}

const SLOT_SEPARATOR = ', '

export default function PageTemplatesOverview({
  rows,
  isLoading,
  loadError,
  search,
  onSearchChange,
  templateHref,
  createHref,
}: PageTemplatesOverviewProps) {
  const { t } = useTranslation('policy')
  const view: ViewMode = useLayoutTier() === 'phone' ? 'cards' : 'list'
  const narrowed = search.trim() !== ''

  const columns: Column<TemplateRow>[] = [
    {
      key: 'name',
      header: t('template.columns.name'),
      render: ({ template }) => (
        <span className='flex min-w-0 flex-col'>
          <span className='font-mono-ui text-[13px]'>{template.name}</span>
          {template.description && (
            <span className='text-[12.5px] font-normal text-neutral-500 dark:text-neutral-400'>
              {template.description}
            </span>
          )}
        </span>
      ),
      sortValue: ({ template }) => template.name,
    },
    {
      key: 'effect',
      header: t('list.columns.effect'),
      render: ({ effect }) => <EffectStatus effect={effect} />,
      sortValue: ({ effect }) => effect ?? '',
    },
    {
      key: 'slots',
      header: t('template.columns.slots'),
      render: ({ slots }) => (
        <span className='font-mono-ui text-[13px]'>{slots.join(SLOT_SEPARATOR)}</span>
      ),
    },
    {
      key: 'policies',
      header: t('template.columns.policies'),
      render: ({ policyCount }) => <span className='tnum'>{policyCount}</span>,
      sortValue: ({ policyCount }) => policyCount,
    },
  ]

  const card: CardSpec<TemplateRow> = {
    title: ({ template }) => template.name,
    subtitle: ({ template, slots }) => template.description ?? slots.join(SLOT_SEPARATOR),
    badges: ({ effect }) => <EffectStatus effect={effect} />,
  }

  const createButton = (
    <Button asChild>
      <Link to={createHref}>
        <Plus /> {t('template.create.action')}
      </Link>
    </Button>
  )

  return (
    <PageShell>
      <PoliciesHeader tab='templates' action={createButton} />
      <div className='space-y-5'>
        <SearchInput
          value={search}
          onChange={onSearchChange}
          placeholder={t('list.search_placeholder')}
        />
        {loadError ? (
          <p role='alert' className='text-sm text-fk-danger'>
            {loadError}
          </p>
        ) : (
          <DataView
            rows={rows}
            columns={columns}
            card={card}
            getKey={({ template }) => template.id}
            getHref={({ template }) => templateHref(template)}
            view={view}
            loading={isLoading}
            emptyLabel={narrowed ? t('template.no_match') : t('template.empty.label')}
            emptyHint={narrowed ? undefined : t('template.empty.hint')}
            emptyAction={narrowed ? undefined : createButton}
          />
        )}
      </div>
    </PageShell>
  )
}
