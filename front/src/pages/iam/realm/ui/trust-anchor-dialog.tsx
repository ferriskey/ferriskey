import { useState, type FormEvent, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { Button, SwitchField } from '@/components/kit'
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Textarea } from '@/components/ui/textarea'
import {
  trustAnchorIssues,
  type TrustAnchorDraft,
  type TrustAnchorField,
  type TrustAnchorIssue,
  type TrustAnchorMode,
} from '../trust-anchors'
import { REALM_NAMESPACE } from '../realm-namespace'

export interface TrustAnchorDialogProps {
  open: boolean
  mode: TrustAnchorMode
  initial: TrustAnchorDraft
  pending: boolean
  onSubmit: (draft: TrustAnchorDraft) => void
  onOpenChange: (open: boolean) => void
}

const CERTIFICATE_PLACEHOLDER = '-----BEGIN CERTIFICATE-----\n…\n-----END CERTIFICATE-----'
const CRL_PLACEHOLDER = 'https://pki.example.com/ca.crl'
const OCSP_PLACEHOLDER = 'https://ocsp.example.com'

function Field({
  label,
  description,
  htmlFor,
  message,
  children,
}: {
  label: string
  description?: string
  htmlFor: string
  message?: string
  children: ReactNode
}) {
  return (
    <div className='space-y-1.5'>
      <label
        htmlFor={htmlFor}
        className='block text-sm font-medium text-neutral-900 dark:text-neutral-100'
      >
        {label}
      </label>
      {description && (
        <p className='text-xs text-neutral-500 dark:text-neutral-400'>{description}</p>
      )}
      <div>{children}</div>
      {message && <p className='text-xs text-fk-danger'>{message}</p>}
    </div>
  )
}

export default function TrustAnchorDialog({
  open,
  mode,
  initial,
  pending,
  onSubmit,
  onOpenChange,
}: TrustAnchorDialogProps) {
  const { t } = useTranslation(REALM_NAMESPACE)
  const [draft, setDraft] = useState(initial)
  const [attempted, setAttempted] = useState(false)
  const [wasOpen, setWasOpen] = useState(open)

  if (open !== wasOpen) {
    setWasOpen(open)
    if (open) {
      setDraft(initial)
      setAttempted(false)
    }
  }

  const issues = trustAnchorIssues(draft, mode)
  const hasIssues = Object.keys(issues).length > 0

  const messages: Partial<Record<TrustAnchorField, string>> = {}
  if (attempted) {
    for (const [field, issue] of Object.entries(issues) as [TrustAnchorField, TrustAnchorIssue][]) {
      messages[field] = t(`certificates.dialog.issues.${issue}`)
    }
  }

  const patch = (next: Partial<TrustAnchorDraft>) => setDraft((current) => ({ ...current, ...next }))

  const submit = (event: FormEvent) => {
    event.preventDefault()
    setAttempted(true)
    if (!hasIssues) onSubmit(draft)
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className='max-h-[90vh] sm:max-w-lg'>
        <form onSubmit={submit} noValidate className='flex min-h-0 flex-col'>
          <DialogHeader>
            <DialogTitle>
              {mode === 'create'
                ? t('certificates.dialog.create_title')
                : t('certificates.dialog.edit_title')}
            </DialogTitle>
            <DialogDescription>{t('certificates.dialog.description')}</DialogDescription>
          </DialogHeader>
          <DialogBody className='scrollbar-hide space-y-4 overflow-y-auto px-1 pb-1'>
            <Field
              label={t('certificates.dialog.name.label')}
              htmlFor='trust-anchor-name'
              message={messages.name}
            >
              <Input
                id='trust-anchor-name'
                value={draft.name}
                placeholder={t('certificates.dialog.name.placeholder')}
                onChange={(e) => patch({ name: e.target.value })}
              />
            </Field>

            {mode === 'create' && (
              <Field
                label={t('certificates.dialog.certificate_pem.label')}
                description={t('certificates.dialog.certificate_pem.description')}
                htmlFor='trust-anchor-pem'
                message={messages.certificatePem}
              >
                <Textarea
                  id='trust-anchor-pem'
                  value={draft.certificatePem}
                  placeholder={CERTIFICATE_PLACEHOLDER}
                  className='font-mono-ui text-xs'
                  rows={8}
                  onChange={(e) => patch({ certificatePem: e.target.value })}
                />
              </Field>
            )}

            <Field
              label={t('certificates.dialog.crl_url.label')}
              description={t('certificates.dialog.crl_url.description')}
              htmlFor='trust-anchor-crl'
              message={messages.crlUrl}
            >
              <Input
                id='trust-anchor-crl'
                value={draft.crlUrl}
                placeholder={CRL_PLACEHOLDER}
                onChange={(e) => patch({ crlUrl: e.target.value })}
              />
            </Field>

            <Field
              label={t('certificates.dialog.ocsp_url.label')}
              description={t('certificates.dialog.ocsp_url.description')}
              htmlFor='trust-anchor-ocsp'
              message={messages.ocspUrl}
            >
              <Input
                id='trust-anchor-ocsp'
                value={draft.ocspUrl}
                placeholder={OCSP_PLACEHOLDER}
                onChange={(e) => patch({ ocspUrl: e.target.value })}
              />
            </Field>

            <Field
              label={t('certificates.dialog.accept_unknown_revocation_status.label')}
              description={t('certificates.dialog.accept_unknown_revocation_status.description')}
              htmlFor='trust-anchor-accept-unknown'
            >
              <SwitchField
                id='trust-anchor-accept-unknown'
                checked={draft.acceptUnknownRevocationStatus}
                onCheckedChange={(value) => patch({ acceptUnknownRevocationStatus: value })}
              />
            </Field>
          </DialogBody>
          <DialogFooter>
            <Button type='button' variant='ghost' size='sm' onClick={() => onOpenChange(false)}>
              {t('certificates.dialog.cancel')}
            </Button>
            <Button type='submit' size='sm' disabled={pending}>
              {mode === 'create'
                ? t('certificates.dialog.create_action')
                : t('certificates.dialog.edit_action')}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
