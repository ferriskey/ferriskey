import { useTranslation } from 'react-i18next'
import type { Schemas } from '@/api/api.client'
import { cn } from '@/lib/utils'
import { tokens } from '@/styles/style-tokens'

type LinkedBody = Extract<Schemas.PolicyBodyBody, { type: 'linked' }>

export function LinkedPolicyBody({ body }: { body: LinkedBody }) {
  const { t } = useTranslation('policy')

  return (
    <div className={cn(tokens.surface.panel, tokens.surface.divider, 'px-4 text-sm')}>
      <p className='py-3 text-neutral-600 dark:text-neutral-400'>{t('linked.description')}</p>
      {Object.entries(body.links).map(([slot, entity]) => (
        <div key={slot} className='flex flex-wrap items-center justify-between gap-x-5 gap-y-1 py-3'>
          <span className='font-mono-ui text-[13px]'>{slot}</span>
          <span className='font-mono-ui text-[13px] break-all text-neutral-600 dark:text-neutral-400'>
            {`${entity.type}::"${entity.id}"`}
          </span>
        </div>
      ))}
    </div>
  )
}
