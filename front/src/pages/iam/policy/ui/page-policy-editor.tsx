import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { DetailHeader, FieldRow, PageShell, Section, SwitchField } from '@/components/kit'
import SaveBar from '@/components/kit/save-bar'
import { Input } from '@/components/ui/input'
import { tokens } from '@/styles/style-tokens'

export interface PolicyDraft {
  name: string
  description: string
  /** Left out for what cannot be turned off, such as a template. */
  enabled?: boolean
}

export interface PagePolicyEditorProps {
  backLabel: string
  title: string
  subtitle?: ReactNode
  draft: PolicyDraft
  nameError?: string
  showSaveBar: boolean
  canSave: boolean
  saveTitle: string
  saveLabel: string
  /** Shown at the end of the header. */
  action?: ReactNode
  notice?: ReactNode
  sourceTitle: string
  /** The Cedar source, or what stands for it. */
  children: ReactNode
  danger?: ReactNode
  onDraftChange: (change: Partial<PolicyDraft>) => void
  onBack: () => void
  onCancel: () => void
  onSave: () => void
}

export default function PagePolicyEditor({
  backLabel,
  title,
  subtitle,
  draft,
  nameError,
  showSaveBar,
  canSave,
  saveTitle,
  saveLabel,
  action,
  notice,
  sourceTitle,
  children,
  danger,
  onDraftChange,
  onBack,
  onCancel,
  onSave,
}: PagePolicyEditorProps) {
  const { t } = useTranslation('policy')

  return (
    <PageShell>
      <DetailHeader
        onBack={onBack}
        backLabel={backLabel}
        title={title}
        caption={
          subtitle && (
            <div className='mt-[7px] text-[15px] text-neutral-500 dark:text-neutral-400'>
              {subtitle}
            </div>
          )
        }
        meta={action}
      />

      <div className={`mt-6 max-w-[800px] ${tokens.page.blockGap}`}>
        {notice && (
          <p className='rounded-lg bg-fk-tile px-[18px] py-3.5 text-sm text-neutral-600 dark:bg-fk-raised dark:text-neutral-300'>
            {notice}
          </p>
        )}

        <Section title={t('form.general')}>
          <FieldRow
            label={t('form.name.label')}
            description={t('form.name.description')}
            htmlFor='policy-name'
          >
            <Input
              id='policy-name'
              value={draft.name}
              onChange={(event) => onDraftChange({ name: event.target.value })}
              className='font-mono-ui'
              aria-invalid={nameError ? true : undefined}
              spellCheck={false}
              autoComplete='off'
            />
            {nameError && <p className='mt-1.5 text-xs text-fk-danger'>{nameError}</p>}
          </FieldRow>
          <FieldRow label={t('form.description.label')} htmlFor='policy-description'>
            <Input
              id='policy-description'
              value={draft.description}
              onChange={(event) => onDraftChange({ description: event.target.value })}
            />
          </FieldRow>
          {draft.enabled !== undefined && (
            <FieldRow
              label={t('form.enabled.label')}
              description={t('form.enabled.description')}
              htmlFor='policy-enabled'
            >
              <SwitchField
                id='policy-enabled'
                checked={draft.enabled}
                onCheckedChange={(enabled) => onDraftChange({ enabled })}
                onLabel={t('status.enabled')}
                offLabel={t('status.disabled')}
              />
            </FieldRow>
          )}
        </Section>

        <Section title={sourceTitle} contained={false}>
          {children}
        </Section>

        {danger}
      </div>

      <SaveBar
        show={showSaveBar}
        title={saveTitle}
        description={canSave ? undefined : t('save.blocked')}
        onCancel={onCancel}
        actions={[{ label: saveLabel, onClick: onSave, disabled: !canSave }]}
      />
    </PageShell>
  )
}
