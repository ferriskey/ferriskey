import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { FieldRow, PageShell, Section, Segmented } from '@/components/kit'
import SaveBar from '@/components/kit/save-bar'
import { Input } from '@/components/ui/input'
import { tokens } from '@/styles/style-tokens'
import { CedarEditor, type CedarCheck } from './cedar-editor'
import { PoliciesHeader } from './policies-header'

export interface SchemaDraft {
  namespace: string
  source: string
}

type SchemaView = 'own' | 'builtin'

export interface PageSchemaProps {
  draft: SchemaDraft
  builtinSource: string | undefined
  check: CedarCheck
  namespaceError?: string
  showSaveBar: boolean
  saveTitle: string
  canSave: boolean
  onDraftChange: (change: Partial<SchemaDraft>) => void
  onCancel?: () => void
  onSave: () => void
}

export default function PageSchema({
  draft,
  builtinSource,
  check,
  namespaceError,
  showSaveBar,
  saveTitle,
  canSave,
  onDraftChange,
  onCancel,
  onSave,
}: PageSchemaProps) {
  const { t } = useTranslation('policy')
  const [view, setView] = useState<SchemaView>('own')

  return (
    <PageShell>
      <PoliciesHeader tab='schema' />

      <div className={`max-w-[800px] ${tokens.page.blockGap}`}>
        <div className='space-y-4'>
          <Segmented
            value={view}
            onChange={(key) => setView(key as SchemaView)}
            items={[
              { key: 'own', label: t('schema.own') },
              { key: 'builtin', label: t('schema.builtin') },
            ]}
          />
          <p className='text-sm text-neutral-600 dark:text-neutral-400'>
            {view === 'own' ? t('schema.description') : t('schema.builtin_description')}
          </p>
          {view === 'own' ? (
            <CedarEditor
              label={t('schema.editor_label')}
              value={draft.source}
              onChange={(source) => onDraftChange({ source })}
              check={check}
              idleLabel={t('schema.idle')}
            />
          ) : (
            <CedarEditor
              readOnly
              label={t('schema.builtin_label')}
              value={builtinSource?.trimEnd() ?? ''}
            />
          )}
        </div>

        {view === 'own' && (
          <Section title={t('form.general')}>
            <FieldRow
              label={t('schema.namespace.label')}
              description={t('schema.namespace.description')}
              htmlFor='schema-namespace'
            >
              <Input
                id='schema-namespace'
                value={draft.namespace}
                onChange={(event) => onDraftChange({ namespace: event.target.value })}
                className='font-mono-ui'
                aria-invalid={namespaceError ? true : undefined}
                spellCheck={false}
                autoComplete='off'
              />
              {namespaceError && <p className='mt-1.5 text-xs text-fk-danger'>{namespaceError}</p>}
            </FieldRow>
          </Section>
        )}
      </div>

      <SaveBar
        show={showSaveBar}
        title={saveTitle}
        description={namespaceError}
        onCancel={onCancel}
        actions={[{ label: t('save.action'), onClick: onSave, disabled: !canSave }]}
      />
    </PageShell>
  )
}
