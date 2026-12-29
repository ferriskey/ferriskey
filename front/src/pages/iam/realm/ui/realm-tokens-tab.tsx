import { useTranslation } from 'react-i18next'
import { DurationInput } from '@/components/ui/duration-input'
import { FieldRow, Section } from '@/components/kit'
import { REALM_NAMESPACE } from '../realm-namespace'

export interface TokensDraft {
  accessTokenLifetime: number
  refreshTokenLifetime: number
  idTokenLifetime: number
  temporaryTokenLifetime: number
  actionTokenMaxLifespanSeconds: number
  actionTokenDefaultLifespanSeconds: number
  passwordResetTtl: number
}

export type TokensErrors = Partial<Record<keyof TokensDraft, string>>

export interface RealmTokensTabProps {
  value: TokensDraft
  errors?: TokensErrors
  onChange: (patch: Partial<TokensDraft>) => void
}

const LIFETIMES: {
  key: keyof TokensDraft
  labelKey: string
  read: (draft: TokensDraft) => number
  patch: (v: number) => Partial<TokensDraft>
}[] = [
  {
    key: 'accessTokenLifetime',
    labelKey: 'tokens.access',
    read: (d) => d.accessTokenLifetime,
    patch: (v) => ({ accessTokenLifetime: v }),
  },
  {
    key: 'refreshTokenLifetime',
    labelKey: 'tokens.refresh',
    read: (d) => d.refreshTokenLifetime,
    patch: (v) => ({ refreshTokenLifetime: v }),
  },
  {
    key: 'idTokenLifetime',
    labelKey: 'tokens.id',
    read: (d) => d.idTokenLifetime,
    patch: (v) => ({ idTokenLifetime: v }),
  },
  {
    key: 'temporaryTokenLifetime',
    labelKey: 'tokens.temporary',
    read: (d) => d.temporaryTokenLifetime,
    patch: (v) => ({ temporaryTokenLifetime: v }),
  },
]

const ACTION_LINK_LIFETIMES: {
  key: keyof TokensDraft
  labelKey: string
  read: (draft: TokensDraft) => number
  patch: (v: number) => Partial<TokensDraft>
}[] = [
  {
    key: 'actionTokenMaxLifespanSeconds',
    labelKey: 'tokens.action_links.max',
    read: (d) => d.actionTokenMaxLifespanSeconds,
    patch: (v) => ({ actionTokenMaxLifespanSeconds: v }),
  },
  {
    key: 'actionTokenDefaultLifespanSeconds',
    labelKey: 'tokens.action_links.default',
    read: (d) => d.actionTokenDefaultLifespanSeconds,
    patch: (v) => ({ actionTokenDefaultLifespanSeconds: v }),
  },
  {
    key: 'passwordResetTtl',
    labelKey: 'tokens.action_links.password_reset',
    read: (d) => d.passwordResetTtl,
    patch: (v) => ({ passwordResetTtl: v }),
  },
]

export default function RealmTokensTab({ value, errors, onChange }: RealmTokensTabProps) {
  const { t } = useTranslation(REALM_NAMESPACE)

  return (
    <>
      <Section title={t('tokens.title')} description={t('tokens.description')}>
        {LIFETIMES.map((lifetime) => (
          <FieldRow
            key={lifetime.key}
            label={t(`${lifetime.labelKey}.label`)}
            description={t(`${lifetime.labelKey}.description`)}
          >
            <div className='max-w-sm'>
              <DurationInput
                label={t(`${lifetime.labelKey}.label`)}
                value={lifetime.read(value)}
                error={errors?.[lifetime.key]}
                onChange={(seconds) => onChange(lifetime.patch(seconds ?? 0))}
              />
            </div>
          </FieldRow>
        ))}
      </Section>

      <Section
        title={t('tokens.action_links.title')}
        description={t('tokens.action_links.description')}
      >
        {ACTION_LINK_LIFETIMES.map((lifetime) => (
          <FieldRow
            key={lifetime.key}
            label={t(`${lifetime.labelKey}.label`)}
            description={t(`${lifetime.labelKey}.description`)}
          >
            <div className='max-w-sm'>
              <DurationInput
                label={t(`${lifetime.labelKey}.label`)}
                value={lifetime.read(value)}
                error={errors?.[lifetime.key]}
                onChange={(seconds) => onChange(lifetime.patch(seconds ?? 0))}
              />
            </div>
          </FieldRow>
        ))}
      </Section>
    </>
  )
}
