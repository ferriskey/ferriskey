import { useTranslation } from 'react-i18next'
import { cn } from '@/lib/utils'
import type { Schemas } from '@/api/api.client'

export type CedarCheck =
  | { status: 'idle' }
  | { status: 'checking' }
  | { status: 'valid' }
  | { status: 'invalid'; issue: Schemas.IssueBody }

const MIN_LINES = 10

export function CedarEditor({
  label,
  value,
  onChange,
  check,
  idleLabel,
  readOnly = false,
}: {
  label: string
  value: string
  onChange?: (value: string) => void
  check?: CedarCheck
  idleLabel?: string
  readOnly?: boolean
}) {
  const lines = Math.max(value.split('\n').length, readOnly ? 1 : MIN_LINES)

  return (
    <div className='overflow-hidden rounded-lg border border-fk-line bg-fk-surface focus-within:border-ring focus-within:ring-3 focus-within:ring-fk-primary-soft'>
      <div className='flex max-h-[560px] overflow-y-auto font-mono-ui text-[13px] leading-[22px]'>
        <pre
          aria-hidden
          className='shrink-0 select-none border-r border-fk-line-soft bg-fk-nav px-3 py-3 text-right text-neutral-400 dark:text-neutral-500'
        >
          {Array.from({ length: lines }, (_, index) => index + 1).join('\n')}
        </pre>
        <textarea
          aria-label={label}
          aria-invalid={check?.status === 'invalid' || undefined}
          value={value}
          onChange={(event) => onChange?.(event.target.value)}
          readOnly={readOnly}
          rows={lines}
          wrap='off'
          spellCheck={false}
          autoComplete='off'
          autoCapitalize='off'
          className='min-w-0 flex-1 resize-none overflow-x-auto overflow-y-hidden bg-transparent px-3 py-3 text-fk-ink outline-none'
        />
      </div>
      {check && <CheckLine check={check} idleLabel={idleLabel} />}
    </div>
  )
}

export function CheckLine({ check, idleLabel }: { check: CedarCheck; idleLabel?: string }) {
  const { t } = useTranslation('policy')

  const text = () => {
    if (check.status === 'idle') return idleLabel ?? t('editor.idle')
    if (check.status === 'checking') return t('editor.checking')
    if (check.status === 'valid') return t('editor.valid')
    const { line, column, message } = check.issue
    return line && column ? t('editor.issue_at', { line, column, message }) : message
  }

  return (
    <p
      role='status'
      className={cn(
        'flex items-start gap-2 border-t border-fk-line-soft px-3 py-2 text-[13px]',
        check.status === 'invalid' ? 'text-fk-danger' : 'text-neutral-500 dark:text-neutral-400'
      )}
    >
      <span
        aria-hidden
        className={cn(
          'mt-[7px] size-[7px] shrink-0 rounded-full',
          check.status === 'valid' && 'bg-fk-success-dot',
          check.status === 'invalid' && 'bg-fk-danger-dot',
          (check.status === 'idle' || check.status === 'checking') && 'bg-neutral-300 dark:bg-neutral-600'
        )}
      />
      {text()}
    </p>
  )
}
