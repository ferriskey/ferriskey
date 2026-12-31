import { useState } from 'react'
import { useNavigate, useParams, useSearchParams } from 'react-router'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import type { Schemas } from '@/api/api.client'
import { useCreatePolicy, useGetPolicyTemplate } from '@/api/policy.api'
import { EmptyState, PageShell } from '@/components/kit'
import { BasicSpinner } from '@/components/ui/spinner'
import { apiErrorMessage } from '@/lib/api-error'
import { POLICIES_URL, type RouterParams } from '@/routes/router'
import { linksFor, type PolicyBody } from '../policy-body'
import { isPolicyName } from '../policy-name'
import { PolicyBodyFields } from '../ui/policy-body-fields'
import PagePolicyEditor, { type PolicyDraft } from '../ui/page-policy-editor'
import { useCedarCheck } from './use-cedar-check'

const TEMPLATE_PARAM = 'template'

const STARTER = `permit (
  principal,
  action,
  resource
);
`

export default function PageCreatePolicyFeature() {
  const { realm_name } = useParams<RouterParams>()
  const realm = realm_name ?? 'master'
  const [params] = useSearchParams()
  const templateId = params.get(TEMPLATE_PARAM) ?? undefined
  const { t } = useTranslation('policy')
  const { data: template, isLoading } = useGetPolicyTemplate({ realm, templateId })

  if (templateId && !template) {
    return (
      <PageShell>
        {isLoading ? (
          <div className='flex justify-center py-16'>
            <BasicSpinner />
          </div>
        ) : (
          <EmptyState label={t('template.not_found.title')} hint={t('template.not_found.hint')} />
        )}
      </PageShell>
    )
  }

  return <CreatePolicy key={templateId} realm={realm} template={template} />
}

function CreatePolicy({
  realm,
  template,
}: {
  realm: string
  template: Schemas.TemplateResponse | undefined
}) {
  const navigate = useNavigate()
  const { t } = useTranslation('policy')
  const { mutate: createPolicy, isPending } = useCreatePolicy()

  // Starts disabled: the starter policy allows everything.
  const [draft, setDraft] = useState<PolicyDraft>({ name: '', description: '', enabled: false })
  const [body, setBody] = useState<PolicyBody>(() =>
    template
      ? { type: 'linked', template_id: template.id, links: linksFor(template) }
      : { type: 'static', source: STARTER }
  )
  const check = useCedarCheck(realm, body)

  const back = () => navigate(POLICIES_URL(realm))
  const named = isPolicyName(draft.name)

  const save = () =>
    createPolicy(
      {
        path: { realm_name: realm },
        query: {},
        body: { ...draft, description: draft.description.trim() || null, body },
      },
      {
        onSuccess: (policy) => {
          toast.success(t('toast.created'))
          navigate(`${POLICIES_URL(realm)}/${policy.id}`)
        },
        onError: (error) => toast.error(apiErrorMessage(error)),
      }
    )

  return (
    <PagePolicyEditor
      backLabel={t('title')}
      title={t('create.title')}
      subtitle={t('create.description')}
      sourceTitle={t('form.rule')}
      draft={draft}
      nameError={draft.name && !named ? t('form.name.invalid') : undefined}
      showSaveBar={draft.name !== ''}
      canSave={named && check.status === 'valid' && !isPending}
      saveTitle={t('create.save_title')}
      saveLabel={t('create.save')}
      onDraftChange={(change) => setDraft((current) => ({ ...current, ...change }))}
      onBack={back}
      onCancel={back}
      onSave={save}
    >
      <PolicyBodyFields body={body} template={template} check={check} onChange={setBody} />
    </PagePolicyEditor>
  )
}
