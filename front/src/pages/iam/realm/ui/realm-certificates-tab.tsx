import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Plus, ShieldAlert, ShieldCheck } from 'lucide-react'
import {
  Button,
  ConfirmDestructiveDialog,
  EmptyState,
  FieldRow,
  Pill,
  Section,
  SwitchField,
} from '@/components/kit'
import { cn } from '@/lib/utils'
import { tokens } from '@/styles/style-tokens'
import { formatTimestamp } from '@/utils/format-date'
import type { CertificateHandling } from '@/lib/certificate-handling'
import {
  EMPTY_TRUST_ANCHOR,
  expiryOf,
  trustAnchorDraft,
  type CertificateRulesDraft,
  type TrustAnchor,
  type TrustAnchorDraft,
} from '../trust-anchors'
import { REALM_NAMESPACE } from '../realm-namespace'
import TrustAnchorDialog from './trust-anchor-dialog'

export interface RealmTrustAnchorsProps {
  items: TrustAnchor[]
  isLoading: boolean
  isError: boolean
  isSaving: boolean
  isDeleting: boolean
  onCreate: (draft: TrustAnchorDraft, onSaved: () => void) => void
  onUpdate: (id: string, draft: TrustAnchorDraft, onSaved: () => void) => void
  onDelete: (id: string) => void
}

export interface RealmCertificatesTabProps {
  certificateHandling: CertificateHandling
  onRetryCertificateHandling: () => void
  rules: CertificateRulesDraft
  anchors: RealmTrustAnchorsProps
  onRulesChange: (patch: Partial<CertificateRulesDraft>) => void
}

type DialogTarget = { mode: 'create' } | { mode: 'edit'; anchor: TrustAnchor }

const CLOCK_REFRESH_MS = 60_000
const REQUIRE_CERTIFICATE_AUTHENTICATION_ID = 'realm-require-certificate-authentication'
const REQUIRE_BOUND_ACCESS_TOKENS_ID = 'realm-require-bound-access-tokens'

const revocationKey = (anchor: TrustAnchor) => {
  if (anchor.crl_url && anchor.ocsp_url) return 'both'
  if (anchor.crl_url) return 'crl'
  if (anchor.ocsp_url) return 'ocsp'
  return 'none'
}

export default function RealmCertificatesTab({
  certificateHandling,
  onRetryCertificateHandling,
  rules,
  anchors,
  onRulesChange,
}: RealmCertificatesTabProps) {
  const { t } = useTranslation(REALM_NAMESPACE)
  const [now, setNow] = useState(() => new Date())
  const dialogSession = useRef(0)
  const [dialogOpen, setDialogOpen] = useState(false)
  const [dialogTarget, setDialogTarget] = useState<DialogTarget>({ mode: 'create' })
  const [deleteTarget, setDeleteTarget] = useState<TrustAnchor | null>(null)

  useEffect(() => {
    const refresh = window.setInterval(() => setNow(new Date()), CLOCK_REFRESH_MS)
    return () => window.clearInterval(refresh)
  }, [])

  const handlingOn = certificateHandling === 'on'

  const open = (target: DialogTarget) => {
    dialogSession.current += 1
    setDialogTarget(target)
    setDialogOpen(true)
  }

  const openCreate = () => open({ mode: 'create' })

  const openEdit = (anchor: TrustAnchor) => open({ mode: 'edit', anchor })

  const changeDialogOpen = (next: boolean) => {
    if (!next) dialogSession.current += 1
    setDialogOpen(next)
  }

  const submit = (draft: TrustAnchorDraft) => {
    const submitted = dialogSession.current
    const close = () => {
      if (dialogSession.current === submitted) setDialogOpen(false)
    }
    if (dialogTarget.mode === 'create') anchors.onCreate(draft, close)
    else anchors.onUpdate(dialogTarget.anchor.id, draft, close)
  }

  const confirmDelete = () => {
    if (!deleteTarget) return
    const { id } = deleteTarget
    setDeleteTarget(null)
    anchors.onDelete(id)
  }

  const body = () => {
    if (anchors.isLoading) {
      return <div className='h-40 animate-pulse rounded bg-neutral-100 dark:bg-fk-raised' />
    }

    if (anchors.isError) {
      return (
        <div className={cn(tokens.surface.panel, 'grid place-items-center px-6 py-12')}>
          <p className='text-sm font-medium text-neutral-700 dark:text-neutral-300'>
            {t('certificates.error.title')}
          </p>
          <p className='mt-1 max-w-sm text-center text-sm text-neutral-500 dark:text-neutral-400'>
            {t('certificates.error.description')}
          </p>
        </div>
      )
    }

    if (anchors.items.length === 0) {
      return (
        <EmptyState
          icon={ShieldCheck}
          label={t('certificates.empty.title')}
          hint={t('certificates.empty.hint')}
        />
      )
    }

    return (
      <div className={cn(tokens.surface.panel, 'overflow-x-auto')}>
        <table className={cn('w-full', tokens.table.text)}>
          <thead>
            <tr
              className={cn(
                'border-b border-fk-line bg-neutral-50/60 text-left dark:bg-fk-surface/60',
                tokens.table.headerText
              )}
            >
              <th className={cn(tokens.table.headerPadding, 'font-medium')}>
                {t('certificates.table.name')}
              </th>
              <th className={cn(tokens.table.headerPadding, 'font-medium')}>
                {t('certificates.table.subject')}
              </th>
              <th className={cn(tokens.table.headerPadding, 'font-medium')}>
                {t('certificates.table.expires')}
              </th>
              <th className={cn(tokens.table.headerPadding, 'font-medium')}>
                {t('certificates.table.revocation')}
              </th>
              <th className={cn(tokens.table.headerPadding, 'text-right font-medium')}>
                <span className='sr-only'>{t('certificates.table.actions')}</span>
              </th>
            </tr>
          </thead>
          <tbody className={tokens.surface.divider}>
            {anchors.items.map((anchor) => {
              const expiry = expiryOf(anchor.not_after, now)

              return (
                <tr key={anchor.id}>
                  <td className={cn(tokens.table.cellPadding, 'text-neutral-900 dark:text-neutral-100')}>
                    {anchor.name}
                  </td>
                  <td className={tokens.table.cellPadding}>
                    <span
                      title={anchor.subject}
                      className='block max-w-xs truncate font-mono-ui text-xs'
                    >
                      {anchor.subject}
                    </span>
                  </td>
                  <td className={cn(tokens.table.cellPadding, 'tnum whitespace-nowrap')}>
                    <span className='inline-flex items-center gap-2'>
                      {formatTimestamp(anchor.not_after)}
                      {expiry === 'expiring' && (
                        <Pill tone='amber'>{t('certificates.expiry.expiring')}</Pill>
                      )}
                      {expiry === 'expired' && (
                        <Pill tone='danger'>{t('certificates.expiry.expired')}</Pill>
                      )}
                    </span>
                  </td>
                  <td className={cn(tokens.table.cellPadding, 'whitespace-nowrap')}>
                    {t(`certificates.revocation.${revocationKey(anchor)}`)}
                  </td>
                  <td className={cn(tokens.table.cellPadding, 'text-right')}>
                    <span className='inline-flex items-center gap-2'>
                      <Button
                        type='button'
                        variant='outline'
                        size='xs'
                        onClick={() => openEdit(anchor)}
                      >
                        {t('certificates.edit.button')}
                      </Button>
                      <Button
                        type='button'
                        variant='destructive'
                        size='xs'
                        disabled={anchors.isDeleting}
                        onClick={() => setDeleteTarget(anchor)}
                      >
                        {t('certificates.delete.button')}
                      </Button>
                    </span>
                  </td>
                </tr>
              )
            })}
          </tbody>
        </table>
      </div>
    )
  }

  return (
    <>
      {certificateHandling === 'off' && (
        <div
          className={cn(tokens.surface.panel, 'flex items-start gap-3 px-4 py-3')}
          role='status'
        >
          <ShieldAlert className='mt-0.5 size-4 shrink-0 text-fk-amber' />
          <div>
            <p className='text-sm font-medium text-neutral-900 dark:text-neutral-100'>
              {t('certificates.disabled.title')}
            </p>
            <p className='mt-0.5 text-xs text-neutral-500 dark:text-neutral-400'>
              {t('certificates.disabled.description')}
            </p>
          </div>
        </div>
      )}

      {certificateHandling === 'unknown' && (
        <p role='status' className='text-xs text-neutral-500 dark:text-neutral-400'>
          {t('certificates.checking.title')}
        </p>
      )}

      {certificateHandling === 'unavailable' && (
        <div
          className={cn(tokens.surface.panel, 'flex items-start gap-3 px-4 py-3')}
          role='alert'
        >
          <ShieldAlert className='mt-0.5 size-4 shrink-0 text-fk-danger' />
          <div className='min-w-0 flex-1'>
            <p className='text-sm font-medium text-neutral-900 dark:text-neutral-100'>
              {t('certificates.unavailable.title')}
            </p>
            <p className='mt-0.5 text-xs text-neutral-500 dark:text-neutral-400'>
              {t('certificates.unavailable.description')}
            </p>
          </div>
          <Button type='button' variant='outline' size='xs' onClick={onRetryCertificateHandling}>
            {t('certificates.unavailable.retry')}
          </Button>
        </div>
      )}

      <Section title={t('certificates.rules.title')} description={t('certificates.rules.description')}>
        <FieldRow
          label={t('certificates.rules.require_certificate_authentication.label')}
          description={t('certificates.rules.require_certificate_authentication.description')}
          htmlFor={REQUIRE_CERTIFICATE_AUTHENTICATION_ID}
        >
          <SwitchField
            id={REQUIRE_CERTIFICATE_AUTHENTICATION_ID}
            checked={rules.requireCertificateAuthentication}
            disabled={!handlingOn && !rules.requireCertificateAuthentication}
            onCheckedChange={(value) => onRulesChange({ requireCertificateAuthentication: value })}
          />
        </FieldRow>
        <FieldRow
          label={t('certificates.rules.require_bound_access_tokens.label')}
          description={t('certificates.rules.require_bound_access_tokens.description')}
          htmlFor={REQUIRE_BOUND_ACCESS_TOKENS_ID}
        >
          <SwitchField
            id={REQUIRE_BOUND_ACCESS_TOKENS_ID}
            checked={rules.requireBoundAccessTokens}
            disabled={!handlingOn && !rules.requireBoundAccessTokens}
            onCheckedChange={(value) => onRulesChange({ requireBoundAccessTokens: value })}
          />
        </FieldRow>
      </Section>

      <Section
        title={t('certificates.anchors.title')}
        description={t('certificates.anchors.description')}
        contained={false}
        action={
          <Button type='button' size='sm' disabled={!handlingOn} onClick={openCreate}>
            <Plus />
            {t('certificates.anchors.add')}
          </Button>
        }
      >
        {body()}
      </Section>

      <TrustAnchorDialog
        open={dialogOpen}
        mode={dialogTarget.mode}
        initial={
          dialogTarget.mode === 'edit' ? trustAnchorDraft(dialogTarget.anchor) : EMPTY_TRUST_ANCHOR
        }
        pending={anchors.isSaving}
        onSubmit={submit}
        onOpenChange={changeDialogOpen}
      />

      <ConfirmDestructiveDialog
        open={deleteTarget !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        resourceName={deleteTarget?.name ?? ''}
        title={t('certificates.delete.confirm_title')}
        description={t('certificates.delete.confirm_description')}
        consequences={[
          t('certificates.delete.consequence_refused'),
          t('certificates.delete.consequence_irreversible'),
        ]}
        confirmLabel={t('certificates.delete.confirm_action')}
        pending={anchors.isDeleting}
        onConfirm={confirmDelete}
      />
    </>
  )
}
