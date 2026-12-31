import type { ReactNode } from 'react'
import { Link } from 'react-router'
import { useTranslation } from 'react-i18next'
import { FieldRow, PageShell, RelationSelect, Section } from '@/components/kit'
import { Button } from '@/components/kit/button'
import { Input } from '@/components/ui/input'
import { Textarea } from '@/components/ui/textarea'
import { userRelationSource } from '@/api/user.relation'
import { cn } from '@/lib/utils'
import { tokens } from '@/styles/style-tokens'
import { PoliciesHeader } from './policies-header'

export interface TestDraft {
  userId: string | undefined
  action: string
  resourceType: string
  resourceId: string
  resourceProperties: string
  context: string
}

export interface TestOutcome {
  allowed: boolean
  decidedBy: { name: string; href: string | undefined }[]
}

export interface PagePolicyTestProps {
  draft: TestDraft
  actions: string[]
  resourceTypes: string[]
  propertiesInvalid: boolean
  contextInvalid: boolean
  canRun: boolean
  outcome: TestOutcome | undefined
  error?: string
  onDraftChange: (change: Partial<TestDraft>) => void
  onRun: () => void
}

const ACTIONS_ID = 'policy-test-actions'
const RESOURCE_TYPES_ID = 'policy-test-resource-types'
const PROPERTIES_EXAMPLE = '{ "amount": 42 }'
const CONTEXT_EXAMPLE = '{ "mfa": true }'

export default function PagePolicyTest({
  draft,
  actions,
  resourceTypes,
  propertiesInvalid,
  contextInvalid,
  canRun,
  outcome,
  error,
  onDraftChange,
  onRun,
}: PagePolicyTestProps) {
  const { t } = useTranslation('policy')

  return (
    <PageShell>
      <PoliciesHeader tab='test' />

      <form
        className={`max-w-[800px] ${tokens.page.blockGap}`}
        onSubmit={(event) => {
          event.preventDefault()
          onRun()
        }}
      >
        <Section title={t('test.title')} description={t('test.description')}>
          <FieldRow label={t('test.who')} description={t('test.who_description')}>
            <div className='[&>button]:h-9'>
              <RelationSelect
                compact
                source={userRelationSource}
                value={draft.userId}
                onChange={(userId) => onDraftChange({ userId })}
                label={t('test.who')}
                noneLabel={t('linked.choose')}
              />
            </div>
          </FieldRow>
          <FieldRow label={t('test.action')} htmlFor='test-action'>
            <Input
              id='test-action'
              list={ACTIONS_ID}
              value={draft.action}
              onChange={(event) => onDraftChange({ action: event.target.value.trim() })}
              className='font-mono-ui'
              spellCheck={false}
              autoComplete='off'
            />
            <Suggestions id={ACTIONS_ID} values={actions} />
          </FieldRow>
          <FieldRow label={t('test.resource')}>
            <div className='flex flex-wrap gap-2'>
              <Input
                aria-label={t('linked.type')}
                placeholder={t('linked.type')}
                list={RESOURCE_TYPES_ID}
                value={draft.resourceType}
                onChange={(event) => onDraftChange({ resourceType: event.target.value.trim() })}
                className='w-full font-mono-ui sm:w-44'
                spellCheck={false}
                autoComplete='off'
              />
              <Input
                aria-label={t('linked.id')}
                placeholder={t('linked.id')}
                value={draft.resourceId}
                onChange={(event) => onDraftChange({ resourceId: event.target.value })}
                className='min-w-40 flex-1 font-mono-ui'
                spellCheck={false}
                autoComplete='off'
              />
            </div>
            <Suggestions id={RESOURCE_TYPES_ID} values={resourceTypes} />
          </FieldRow>
          <JsonRow
            id='test-properties'
            label={t('test.properties')}
            description={t('test.properties_description')}
            placeholder={PROPERTIES_EXAMPLE}
            value={draft.resourceProperties}
            invalid={propertiesInvalid}
            onChange={(resourceProperties) => onDraftChange({ resourceProperties })}
          />
          <JsonRow
            id='test-context'
            label={t('test.context')}
            description={t('test.context_description')}
            placeholder={CONTEXT_EXAMPLE}
            value={draft.context}
            invalid={contextInvalid}
            onChange={(context) => onDraftChange({ context })}
          />
        </Section>

        <Button type='submit' disabled={!canRun}>
          {t('test.run')}
        </Button>

        <div role='status'>
          {error && (
            <Verdict tone='danger' title={t('test.error')}>
              <p className='break-words'>{error}</p>
            </Verdict>
          )}
          {outcome && (
            <Verdict
              tone={outcome.allowed ? 'success' : 'danger'}
              title={outcome.allowed ? t('test.allowed') : t('test.denied')}
            >
              {outcome.decidedBy.length === 0 ? (
                <p>{t('test.no_policy')}</p>
              ) : (
                <>
                  <p>{t('test.decided_by', { count: outcome.decidedBy.length })}</p>
                  <ul className='mt-1 space-y-1 font-mono-ui text-[13px]'>
                    {outcome.decidedBy.map(({ name, href }) => (
                      <li key={name}>
                        {href ? (
                          <Link to={href} className='underline underline-offset-4'>
                            {name}
                          </Link>
                        ) : (
                          name
                        )}
                      </li>
                    ))}
                  </ul>
                </>
              )}
            </Verdict>
          )}
        </div>
      </form>
    </PageShell>
  )
}

function Suggestions({ id, values }: { id: string; values: string[] }) {
  return (
    <datalist id={id}>
      {values.map((value) => (
        <option key={value} value={value} />
      ))}
    </datalist>
  )
}

function JsonRow({
  id,
  label,
  description,
  placeholder,
  value,
  invalid,
  onChange,
}: {
  id: string
  label: string
  description: string
  placeholder: string
  value: string
  invalid: boolean
  onChange: (value: string) => void
}) {
  const { t } = useTranslation('policy')

  return (
    <FieldRow label={label} description={description} htmlFor={id}>
      <Textarea
        id={id}
        rows={3}
        value={value}
        placeholder={placeholder}
        onChange={(event) => onChange(event.target.value)}
        aria-invalid={invalid || undefined}
        className='font-mono-ui text-[13px]'
        spellCheck={false}
      />
      {invalid && <p className='mt-1.5 text-xs text-fk-danger'>{t('test.invalid_json')}</p>}
    </FieldRow>
  )
}

function Verdict({
  tone,
  title,
  children,
}: {
  tone: 'success' | 'danger'
  title: string
  children: ReactNode
}) {
  return (
    <div
      className={cn(
        'rounded-lg border px-[18px] py-3.5 text-sm text-neutral-600 dark:text-neutral-300',
        tone === 'success'
          ? 'border-fk-success-border bg-fk-success-soft'
          : 'border-fk-danger-border bg-fk-danger-soft/40'
      )}
    >
      <p
        className={cn(
          'mb-1 text-base font-semibold',
          tone === 'success' ? 'text-fk-success' : 'text-fk-danger'
        )}
      >
        {title}
      </p>
      {children}
    </div>
  )
}
