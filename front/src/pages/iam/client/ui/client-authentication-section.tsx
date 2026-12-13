import { useTranslation } from 'react-i18next'
import { Button } from '@/components/kit/button'
import { FieldRow, Section, Segmented, SwitchField } from '@/components/kit'
import { Input } from '@/components/ui/input'
import { Textarea } from '@/components/ui/textarea'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import type { CertificateHandling } from '@/lib/certificate-handling'
import {
  CERTIFICATE_SUBJECT_KINDS,
  CONFIDENTIAL_AUTH_METHODS,
  needsKeys,
  needsSubject,
  requiresCertificate,
  type CertificateSubjectKind,
  type ClientAuthenticationDraft,
  type ConfidentialAuthMethod,
  type KeySource,
} from '../client-authentication'

const JWKS_URI_PLACEHOLDER = 'https://app.example.com/.well-known/jwks.json'
const JWKS_PLACEHOLDER = '{ "keys": [ … ] }'

const SUBJECT_PLACEHOLDERS: Record<CertificateSubjectKind, string> = {
  subject_dn: 'CN=billing-service,O=Example,C=FR',
  subject_dn_pattern: 'CN=billing-.*,O=Example,C=FR',
  san_dns: 'billing.example.com',
  san_uri: 'spiffe://example.com/billing',
  san_ip: '10.0.0.12',
  san_email: 'billing@example.com',
}

export interface ClientAuthenticationSectionProps {
  draft: ClientAuthenticationDraft
  confidential: boolean
  storedMethod: ConfidentialAuthMethod
  storedBoundAccessTokens: boolean
  consoleClient: boolean
  certificateHandling: CertificateHandling
  onRetryCertificateHandling: () => void
  error?: string
  dirty: boolean
  saving: boolean
  onChange: (patch: Partial<ClientAuthenticationDraft>) => void
  onDiscard: () => void
  onSave: () => void
}

export default function ClientAuthenticationSection({
  draft,
  confidential,
  storedMethod,
  storedBoundAccessTokens,
  consoleClient,
  certificateHandling,
  onRetryCertificateHandling,
  error,
  dirty,
  saving,
  onChange,
  onDiscard,
  onSave,
}: ClientAuthenticationSectionProps) {
  const { t } = useTranslation('client')
  const certificatesOn = certificateHandling === 'on'
  const certificatesOff = certificateHandling === 'off'
  const bindingLocksTheConsoleOut = consoleClient && !storedBoundAccessTokens
  const boundTokensDescription = () => {
    if (bindingLocksTheConsoleOut) return t('credentials.authentication.bound_tokens.console_client')
    if (certificatesOff && !storedBoundAccessTokens) {
      return t('credentials.authentication.certificates_disabled')
    }
    return t('credentials.authentication.bound_tokens.description')
  }

  return (
    <Section
      title={t(
        confidential
          ? 'credentials.authentication.title'
          : 'credentials.authentication.bound_tokens.title'
      )}
      description={t(
        confidential
          ? 'credentials.authentication.description'
          : 'credentials.authentication.bound_tokens.section_description'
      )}
    >
      {certificateHandling === 'unknown' && (
        <p role='status' className='pt-3 text-xs text-neutral-500 dark:text-neutral-400'>
          {t('credentials.authentication.certificates_checking')}
        </p>
      )}
      {certificateHandling === 'unavailable' && (
        <div role='alert' className='flex flex-wrap items-center gap-3 pt-3'>
          <p className='text-xs text-fk-danger'>
            {t('credentials.authentication.certificates_unavailable')}
          </p>
          <Button type='button' variant='outline' size='xs' onClick={onRetryCertificateHandling}>
            {t('credentials.authentication.certificates_retry')}
          </Button>
        </div>
      )}

      {confidential && (
        <>
          <FieldRow
            label={t('credentials.authentication.method.label')}
            description={t(`credentials.authentication.method.hint.${draft.method}`)}
            htmlFor='client-auth-method'
          >
            <div className='max-w-lg'>
              <Select
                value={draft.method}
                onValueChange={(value) => onChange({ method: value as ConfidentialAuthMethod })}
              >
                <SelectTrigger id='client-auth-method' className='w-full'>
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {CONFIDENTIAL_AUTH_METHODS.map((method) => (
                    <SelectItem
                      key={method}
                      value={method}
                      disabled={
                        requiresCertificate(method) && !certificatesOn && method !== storedMethod
                      }
                    >
                      {t(`credentials.authentication.method.options.${method}`)}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              {certificatesOff && (
                <p className='mt-1.5 text-xs text-neutral-500 dark:text-neutral-400'>
                  {t('credentials.authentication.certificates_disabled')}
                </p>
              )}
            </div>
          </FieldRow>

          {needsKeys(draft.method) && (
            <FieldRow
              label={t('credentials.authentication.keys.label')}
              description={t('credentials.authentication.keys.description')}
              htmlFor='client-auth-keys'
            >
              <div className='max-w-lg space-y-2'>
                <Segmented
                  items={[
                    { key: 'jwks_uri', label: t('credentials.authentication.keys.uri') },
                    { key: 'jwks', label: t('credentials.authentication.keys.inline') },
                  ]}
                  value={draft.keySource}
                  onChange={(key) => onChange({ keySource: key as KeySource })}
                />
                {draft.keySource === 'jwks_uri' ? (
                  <Input
                    id='client-auth-keys'
                    value={draft.jwksUri}
                    placeholder={JWKS_URI_PLACEHOLDER}
                    onChange={(e) => onChange({ jwksUri: e.target.value })}
                  />
                ) : (
                  <Textarea
                    id='client-auth-keys'
                    value={draft.jwks}
                    placeholder={JWKS_PLACEHOLDER}
                    className='font-mono-ui text-xs'
                    rows={8}
                    onChange={(e) => onChange({ jwks: e.target.value })}
                  />
                )}
              </div>
            </FieldRow>
          )}

          {needsSubject(draft.method) && (
            <FieldRow
              label={t('credentials.authentication.subject.label')}
              description={t('credentials.authentication.subject.description')}
              htmlFor='client-auth-subject'
            >
              <div className='flex max-w-lg flex-col gap-2 sm:flex-row'>
                <Select
                  value={draft.subjectKind}
                  onValueChange={(value) => onChange({ subjectKind: value as CertificateSubjectKind })}
                >
                  <SelectTrigger
                    aria-label={t('credentials.authentication.subject.kind_label')}
                    className='w-full sm:w-52'
                  >
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {CERTIFICATE_SUBJECT_KINDS.map((kind) => (
                      <SelectItem key={kind} value={kind}>
                        {t(`credentials.authentication.subject.kinds.${kind}`)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
                <Input
                  id='client-auth-subject'
                  aria-label={t('credentials.authentication.subject.value_label')}
                  value={draft.subjectValue}
                  placeholder={SUBJECT_PLACEHOLDERS[draft.subjectKind]}
                  onChange={(e) => onChange({ subjectValue: e.target.value })}
                />
              </div>
            </FieldRow>
          )}
        </>
      )}

      <FieldRow
        label={t('credentials.authentication.bound_tokens.label')}
        description={boundTokensDescription()}
        htmlFor='client-bound-access-tokens'
      >
        <SwitchField
          id='client-bound-access-tokens'
          checked={draft.boundAccessTokens}
          disabled={bindingLocksTheConsoleOut || (!certificatesOn && !storedBoundAccessTokens)}
          onCheckedChange={(value) => onChange({ boundAccessTokens: value })}
        />
      </FieldRow>

      {error && <p className='pb-2 text-xs text-fk-danger'>{error}</p>}

      {dirty && (
        <div className='flex justify-end gap-2 py-3'>
          <Button type='button' variant='outline' size='sm' onClick={onDiscard}>
            {t('shared.discard')}
          </Button>
          <Button type='button' size='sm' disabled={saving || Boolean(error)} onClick={onSave}>
            {t('shared.save')}
          </Button>
        </div>
      )}
    </Section>
  )
}
