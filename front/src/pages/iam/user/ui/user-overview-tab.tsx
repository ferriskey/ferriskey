import { Check, Lock, Unlock } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { Input } from '@/components/ui/input'
import { Button } from '@/components/kit/button'
import { FieldRow, Section, SwitchField } from '@/components/kit'
import { DangerZone } from '@/components/kit/danger-zone'
import { cn } from '@/lib/utils'
import { formatTimestamp } from '@/utils/format-date'
import type { Schemas } from '@/api/api.client'
import { getUserLockoutState, useLockoutNow } from '../lockout'

type User = Schemas.User
type RequiredAction = Schemas.RequiredAction

const REQUIRED_ACTIONS: RequiredAction[] = [
  'verify_email',
  'update_password',
  'configure_otp',
  'configure_passkey',
]

export interface UserOverviewTabProps {
  user: User
  username: string
  firstname: string
  lastname: string
  email: string
  enabled: boolean
  emailVerified: boolean
  requiredActions: RequiredAction[]
  emailError?: string
  onFirstnameChange: (v: string) => void
  onLastnameChange: (v: string) => void
  onEmailChange: (v: string) => void
  onEnabledChange: (v: boolean) => void
  onEmailVerifiedChange: (v: boolean) => void
  onRequiredActionsChange: (next: RequiredAction[]) => void
  onUnlock: () => void
  isUnlocking?: boolean
  onDelete: () => void
}

export default function UserOverviewTab({
  user,
  username,
  firstname,
  lastname,
  email,
  enabled,
  emailVerified,
  requiredActions,
  emailError,
  onFirstnameChange,
  onLastnameChange,
  onEmailChange,
  onEnabledChange,
  onEmailVerifiedChange,
  onRequiredActionsChange,
  onUnlock,
  isUnlocking = false,
  onDelete,
}: UserOverviewTabProps) {
  const { t } = useTranslation('user')
  const lockoutNow = useLockoutNow([user])
  const lockout = getUserLockoutState(user, lockoutNow)

  const toggleAction = (action: RequiredAction) =>
    onRequiredActionsChange(
      requiredActions.includes(action)
        ? requiredActions.filter((a) => a !== action)
        : [...requiredActions, action]
    )

  return (
    <>
      {lockout.kind !== 'unlocked' && (
        <div
          className={cn(
            'flex flex-wrap items-center justify-between gap-3 rounded-sm border px-4 py-3',
            lockout.kind === 'permanent'
              ? 'border-fk-danger-border bg-fk-danger-soft/50'
              : 'border-fk-amber-border bg-fk-amber-soft/50'
          )}
        >
          <div className='flex min-w-0 items-start gap-2.5'>
            <Lock
              className={cn(
                'mt-0.5 size-4 shrink-0',
                lockout.kind === 'permanent' ? 'text-fk-danger' : 'text-fk-amber'
              )}
              strokeWidth={2}
            />
            <div className='min-w-0'>
              <p className='text-sm font-medium text-neutral-900 dark:text-neutral-100'>
                {lockout.kind === 'permanent'
                  ? t('detail.overview.lockout.permanent_title')
                  : t('detail.overview.lockout.temporary_title')}
              </p>
              <p className='mt-0.5 text-xs text-neutral-600 dark:text-neutral-300'>
                {lockout.kind === 'permanent'
                  ? lockout.lockedAt
                    ? t('detail.overview.lockout.permanent_description_at', {
                        timestamp: formatTimestamp(lockout.lockedAt),
                      })
                    : t('detail.overview.lockout.permanent_description')
                  : t('detail.overview.lockout.temporary_description', {
                      until: formatTimestamp(lockout.lockedUntil),
                    })}
              </p>
            </div>
          </div>
          <Button variant='secondary' size='sm' onClick={onUnlock} disabled={isUnlocking}>
            <Unlock className='size-3.5' strokeWidth={2} />
            {isUnlocking
              ? t('detail.overview.lockout.unlocking')
              : t('detail.overview.lockout.unlock')}
          </Button>
        </div>
      )}

      <Section title={t('detail.overview.identity.title')}>
        <FieldRow
          label={t('detail.overview.identity.username.label')}
          description={t('detail.overview.identity.username.description')}
          htmlFor='user-username'
        >
          <Input
            id='user-username'
            value={username}
            disabled
            className='max-w-sm'
          />
        </FieldRow>

        <FieldRow
          label={t('detail.overview.identity.name.label')}
          description={t('detail.overview.identity.name.description')}
        >
          <div className='flex max-w-sm gap-2'>
            <Input
              value={firstname}
              onChange={(e) => onFirstnameChange(e.target.value)}
              placeholder={t('detail.overview.identity.name.firstname_placeholder')}
              aria-label={t('detail.overview.identity.name.firstname_placeholder')}
            />
            <Input
              value={lastname}
              onChange={(e) => onLastnameChange(e.target.value)}
              placeholder={t('detail.overview.identity.name.lastname_placeholder')}
              aria-label={t('detail.overview.identity.name.lastname_placeholder')}
            />
          </div>
        </FieldRow>

        <FieldRow
          label={t('detail.overview.identity.email.label')}
          description={t('detail.overview.identity.email.description')}
          htmlFor='user-email'
        >
          <Input
            id='user-email'
            type='email'
            value={email}
            onChange={(e) => onEmailChange(e.target.value)}
            className='max-w-sm'
            aria-invalid={Boolean(emailError)}
          />
          {emailError && <p className='mt-1.5 text-xs text-fk-danger'>{emailError}</p>}
        </FieldRow>

        <FieldRow
          label={t('detail.overview.identity.enabled.label')}
          description={t('detail.overview.identity.enabled.description')}
        >
          <SwitchField checked={enabled} onCheckedChange={onEnabledChange} />
        </FieldRow>

        <FieldRow
          label={t('detail.overview.identity.email_verified.label')}
          description={t('detail.overview.identity.email_verified.description')}
        >
          <SwitchField
            checked={emailVerified}
            onCheckedChange={onEmailVerifiedChange}
            onLabel={t('detail.overview.identity.email_verified.switch_on')}
            offLabel={t('detail.overview.identity.email_verified.switch_off')}
          />
        </FieldRow>
      </Section>

      <Section
        title={t('detail.overview.required_actions.title')}
        description={
          requiredActions.length > 0
            ? t('detail.overview.required_actions.description', {
                count: requiredActions.length,
              })
            : t('detail.overview.required_actions.empty_description')
        }
        contained={false}
      >
        <div className='grid gap-2 sm:grid-cols-2'>
          {REQUIRED_ACTIONS.map((action) => {
            const on = requiredActions.includes(action)
            return (
              <button
                key={action}
                type='button'
                role='switch'
                aria-checked={on}
                onClick={() => toggleAction(action)}
                className={cn(
                  'flex cursor-pointer flex-col gap-0.5 rounded-md border p-3 text-left transition-colors',
                  'focus-visible:outline-none focus-visible:ring-3 focus-visible:ring-fk-primary/30',
                  on
                    ? 'border-fk-primary-border bg-fk-primary-soft'
                    : 'border-fk-line bg-white hover:bg-neutral-50 dark:bg-fk-surface dark:hover:bg-fk-surface'
                )}
              >
                <span className='flex items-center gap-2'>
                  <span
                    className={cn(
                      'grid size-4 shrink-0 place-items-center rounded border transition-colors',
                      on ? 'border-fk-primary bg-fk-primary text-white' : 'border-fk-line bg-white dark:bg-fk-surface'
                    )}
                  >
                    {on && <Check className='size-2.5' strokeWidth={3} />}
                  </span>
                  <span
                    className={cn(
                      'text-xs font-medium',
                      on ? 'text-fk-primary-text' : 'text-neutral-900 dark:text-neutral-100'
                    )}
                  >
                    {t(`detail.overview.required_actions.options.${action}.label`)}
                  </span>
                  <span className='flex-1' />
                  <span className='font-mono-ui text-[11px] text-neutral-400 dark:text-neutral-500'>
                    {action}
                  </span>
                </span>
                <span
                  className={cn(
                    'pl-6 text-xs leading-relaxed',
                    on ? 'text-fk-primary-text/80' : 'text-neutral-500 dark:text-neutral-400'
                  )}
                >
                  {t(`detail.overview.required_actions.options.${action}.hint`)}
                </span>
              </button>
            )
          })}
        </div>
      </Section>

      <DangerZone
        resourceName={user.username}
        label={t('detail.overview.danger.label')}
        description={t('detail.overview.danger.description')}
        buttonLabel={t('detail.overview.danger.button')}
        confirmTitle={t('detail.overview.danger.confirm_title')}
        confirmDescription={t('detail.overview.danger.confirm_description', {
          username: user.username,
        })}
        onConfirm={onDelete}
      />
    </>
  )
}
