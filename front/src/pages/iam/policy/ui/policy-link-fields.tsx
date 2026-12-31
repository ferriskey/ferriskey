import { useTranslation } from 'react-i18next'
import { Link } from 'react-router'
import { FieldRow, RelationSelect, type RelationSource } from '@/components/kit'
import { Input } from '@/components/ui/input'
import type { Schemas } from '@/api/api.client'
import { clientRelationSource } from '@/api/client.relation'
import { roleRelationSource } from '@/api/role.relation'
import { userRelationSource } from '@/api/user.relation'
import { cn } from '@/lib/utils'
import { tokens } from '@/styles/style-tokens'
import { NO_ENTITY, type PolicyLinks } from '../policy-body'
import type { TemplateSlot } from '../template-slots'
import { CheckLine, type CedarCheck } from './cedar-editor'

/** The types whose identifiers FerrisKey knows. Any other type is an application's own. */
const PICKABLE: Record<string, RelationSource> = {
  'FerrisKey::User': userRelationSource,
  'FerrisKey::Role': roleRelationSource,
  'FerrisKey::Client': clientRelationSource,
}

const TYPE_SUGGESTIONS = [...Object.keys(PICKABLE), 'FerrisKey::Group', 'FerrisKey::Organization']
const TYPE_SUGGESTIONS_ID = 'policy-link-types'

export function PolicyLinkFields({
  template,
  templateHref,
  slots,
  links,
  check,
  onChange,
}: {
  template: Schemas.TemplateResponse
  templateHref: string
  slots: readonly TemplateSlot[]
  links: PolicyLinks
  check: CedarCheck
  onChange: (links: PolicyLinks) => void
}) {
  const { t } = useTranslation('policy')

  const slotText: Record<TemplateSlot, { label: string; description: string }> = {
    '?principal': {
      label: t('linked.principal.label'),
      description: t('linked.principal.description'),
    },
    '?resource': {
      label: t('linked.resource.label'),
      description: t('linked.resource.description'),
    },
  }

  return (
    <div className={cn(tokens.surface.panel, 'overflow-hidden')}>
      <div className={cn(tokens.surface.divider, 'px-4')}>
        <FieldRow label={t('linked.template')} description={template.description ?? undefined}>
          <Link to={templateHref} className='font-mono-ui text-[13px] underline underline-offset-4'>
            {template.name}
          </Link>
        </FieldRow>
        {slots.map((slot) => {
          const entity = links[slot] ?? NO_ENTITY
          const source = PICKABLE[entity.type]
          const change = (next: Partial<Schemas.EntityRefBody>) =>
            onChange({ ...links, [slot]: { ...entity, ...next } })

          return (
            <FieldRow
              key={slot}
              label={slotText[slot].label}
              description={slotText[slot].description}
            >
              <div className='flex flex-wrap gap-2'>
                <Input
                  aria-label={t('linked.type')}
                  placeholder={t('linked.type')}
                  list={TYPE_SUGGESTIONS_ID}
                  value={entity.type}
                  onChange={(event) => change({ type: event.target.value, id: '' })}
                  className='w-full font-mono-ui sm:w-44'
                  spellCheck={false}
                  autoComplete='off'
                />
                <div className='min-w-40 flex-1 [&>button]:h-9'>
                  {source ? (
                    <RelationSelect
                      key={entity.type}
                      compact
                      source={source}
                      value={entity.id || undefined}
                      onChange={(id) => change({ id: id ?? '' })}
                      label={t('linked.id')}
                      noneLabel={t('linked.choose')}
                    />
                  ) : (
                    <Input
                      aria-label={t('linked.id')}
                      placeholder={t('linked.id')}
                      value={entity.id}
                      onChange={(event) => change({ id: event.target.value })}
                      className='font-mono-ui'
                      spellCheck={false}
                      autoComplete='off'
                    />
                  )}
                </div>
              </div>
            </FieldRow>
          )
        })}
      </div>
      <datalist id={TYPE_SUGGESTIONS_ID}>
        {TYPE_SUGGESTIONS.map((type) => (
          <option key={type} value={type} />
        ))}
      </datalist>
      <CheckLine check={check} idleLabel={t('linked.idle')} />
    </div>
  )
}
