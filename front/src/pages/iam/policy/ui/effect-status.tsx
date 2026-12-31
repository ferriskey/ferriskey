import { useTranslation } from 'react-i18next'
import { cn } from '@/lib/utils'
import type { PolicyEffect } from '../policy-effect'

export function EffectStatus({ effect }: { effect: PolicyEffect | undefined }) {
  const { t } = useTranslation('policy')
  if (!effect) return null

  const permits = effect === 'permit'
  return (
    <span
      className={cn(
        'inline-flex items-center gap-[7px] whitespace-nowrap text-[13px]',
        permits ? 'text-fk-success' : 'text-fk-danger'
      )}
    >
      <span
        aria-hidden
        className={cn('size-[7px] rounded-full', permits ? 'bg-fk-success-dot' : 'bg-fk-danger-dot')}
      />
      {permits ? t('effect.permit') : t('effect.forbid')}
    </span>
  )
}
