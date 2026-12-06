import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Pencil, Plus, Trash2, TriangleAlert, Workflow } from 'lucide-react'
import { Button } from '@/components/kit/button'
import { EmptyState, Pill, Section } from '@/components/kit'
import { ConfirmDeleteAlert } from '@/components/confirm-delete-alert'
import { tokens } from '@/styles/style-tokens'
import type { Schemas } from '@/api/api.client'

type Mapper = Schemas.IdentityProviderMapperResponse

export interface ProviderMappersTabProps {
  mappers: Mapper[]
  isLoading: boolean
  isError: boolean
  onRetry: () => void
  typeName: (type: string) => string
  renderTarget: (mapper: Mapper) => React.ReactNode
  onCreate: () => void
  onEdit: (mapper: Mapper) => void
  onDelete: (mapper: Mapper) => void
}

export default function ProviderMappersTab({
  mappers,
  isLoading,
  isError,
  onRetry,
  typeName,
  renderTarget,
  onCreate,
  onEdit,
  onDelete,
}: ProviderMappersTabProps) {
  const { t } = useTranslation('identity-provider')
  const [pendingDelete, setPendingDelete] = useState<Mapper | null>(null)

  const createButton = (
    <Button size='sm' onClick={onCreate}>
      <Plus /> {t('mappers.add')}
    </Button>
  )

  return (
    <>
      <Section
        title={t('mappers.title')}
        description={t('mappers.description')}
        action={mappers.length > 0 ? createButton : undefined}
        contained={mappers.length > 0}
      >
        {mappers.length > 0 ? (
          <ul className={tokens.surface.divider}>
            {mappers.map((mapper) => (
              <li key={mapper.id} className='flex items-center gap-3 py-2.5'>
                <div className='min-w-0 flex-1'>
                  <div className='flex flex-wrap items-center gap-2'>
                    <p className='text-xs font-medium text-neutral-900 dark:text-neutral-100'>
                      {mapper.name}
                    </p>
                    <Pill tone='violet'>{typeName(mapper.type)}</Pill>
                    <Pill tone={mapper.sync_mode === 'force' ? 'amber' : 'neutral'}>
                      {t(`mappers.sync.${mapper.sync_mode}.label`)}
                    </Pill>
                  </div>
                  <p className='mt-0.5 truncate font-mono-ui text-[11px] text-neutral-400 dark:text-neutral-500'>
                    {renderTarget(mapper)}
                  </p>
                </div>

                <Button
                  variant='ghost'
                  size='icon'
                  aria-label={t('mappers.edit_mapper', { name: mapper.name })}
                  onClick={() => onEdit(mapper)}
                  className='size-7 text-neutral-400 hover:text-neutral-900 dark:text-neutral-500'
                >
                  <Pencil />
                </Button>
                <Button
                  variant='ghost'
                  size='icon'
                  aria-label={t('mappers.delete_mapper', { name: mapper.name })}
                  onClick={() => setPendingDelete(mapper)}
                  className='size-7 text-neutral-400 hover:text-fk-danger dark:text-neutral-500'
                >
                  <Trash2 />
                </Button>
              </li>
            ))}
          </ul>
        ) : isError ? (
          <EmptyState
            icon={TriangleAlert}
            compact
            label={t('mappers.load_error.title')}
            hint={t('mappers.load_error.hint')}
            action={
              <Button size='sm' variant='outline' onClick={onRetry}>
                {t('mappers.load_error.retry')}
              </Button>
            }
          />
        ) : isLoading ? (
          <div className='h-16 animate-pulse rounded-sm bg-neutral-100 dark:bg-fk-raised' />
        ) : (
          <EmptyState
            icon={Workflow}
            compact
            label={t('mappers.empty.title')}
            hint={t('mappers.empty.hint')}
            action={createButton}
          />
        )}
      </Section>

      <ConfirmDeleteAlert
        open={Boolean(pendingDelete)}
        title={t('mappers.delete.title')}
        description={
          pendingDelete ? t('mappers.delete.description', { name: pendingDelete.name }) : ''
        }
        onConfirm={() => {
          if (!pendingDelete) return
          onDelete(pendingDelete)
          setPendingDelete(null)
        }}
        onCancel={() => setPendingDelete(null)}
      />
    </>
  )
}
