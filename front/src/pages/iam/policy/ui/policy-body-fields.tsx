import { useParams } from 'react-router'
import { useTranslation } from 'react-i18next'
import type { Schemas } from '@/api/api.client'
import { POLICY_TEMPLATES_URL, type RouterParams } from '@/routes/router'
import type { PolicyBody } from '../policy-body'
import { slotsOf } from '../template-slots'
import { CedarEditor, type CedarCheck } from './cedar-editor'
import { PolicyLinkFields } from './policy-link-fields'

/** Edits a policy's rule: its Cedar source, or what fills the blanks of its template. */
export function PolicyBodyFields({
  body,
  template,
  check,
  onChange,
}: {
  body: PolicyBody
  template: Schemas.TemplateResponse | undefined
  check: CedarCheck
  onChange: (body: PolicyBody) => void
}) {
  const { realm_name } = useParams<RouterParams>()
  const { t } = useTranslation('policy')

  if (body.type === 'static') {
    return (
      <CedarEditor
        label={t('editor.policy_label')}
        value={body.source}
        onChange={(source) => onChange({ type: 'static', source })}
        check={check}
      />
    )
  }
  if (!template) return null

  return (
    <PolicyLinkFields
      template={template}
      templateHref={`${POLICY_TEMPLATES_URL(realm_name)}/${template.id}`}
      slots={slotsOf(template.source)}
      links={body.links}
      check={check}
      onChange={(links) => onChange({ ...body, links })}
    />
  )
}
