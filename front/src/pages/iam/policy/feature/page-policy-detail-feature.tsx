import { useState } from 'react'
import { useNavigate, useParams } from 'react-router'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import type { Schemas } from '@/api/api.client'
import {
  useDeletePolicy,
  useGetPolicy,
  useGetPolicyTemplate,
  useUpdatePolicy,
} from '@/api/policy.api'
import { useCrumbLabel } from '@/components/shell/crumb-store'
import { EmptyState, PageShell } from '@/components/kit'
import { DangerZone } from '@/components/kit/danger-zone'
import { BasicSpinner } from '@/components/ui/spinner'
import { apiErrorMessage } from '@/lib/api-error'
import { POLICIES_URL, type RouterParams } from '@/routes/router'
import { effectOf } from '../policy-effect'
import { linksFor, type PolicyBody } from '../policy-body'
import { isPolicyName } from '../policy-name'
import { EffectStatus } from '../ui/effect-status'
import PagePolicyEditor, { type PolicyDraft } from '../ui/page-policy-editor'
import { PolicyBodyFields } from '../ui/policy-body-fields'
import { useCedarCheck } from './use-cedar-check'

export default function PagePolicyDetailFeature() {
  const { realm_name, policy_id } = useParams<RouterParams>()
  const realm = realm_name ?? 'master'
  const { t } = useTranslation('policy')
  const { data: policy, isLoading } = useGetPolicy({ realm, policyId: policy_id ?? '' })
  useCrumbLabel(policy_id, policy?.name)

  const templateId = policy?.body.type === 'linked' ? policy.body.template_id : undefined
  const { data: template, isLoading: isTemplateLoading } = useGetPolicyTemplate({
    realm,
    templateId,
  })
  const loading = isLoading || isTemplateLoading

  if (loading || !policy) {
    return (
      <PageShell>
        {loading ? (
          <div className='flex justify-center py-16'>
            <BasicSpinner />
          </div>
        ) : (
          <EmptyState label={t('detail.not_found.title')} hint={t('detail.not_found.hint')} />
        )}
      </PageShell>
    )
  }

  return <PolicyDetail key={policy.id} realm={realm} policy={policy} template={template} />
}

const draftOf = (policy: Schemas.PolicyResponse): PolicyDraft => ({
  name: policy.name,
  description: policy.description ?? '',
  enabled: policy.enabled,
})

const bodyOf = (
  policy: Schemas.PolicyResponse,
  template: Schemas.TemplateResponse | undefined
): PolicyBody =>
  policy.body.type === 'linked' && template
    ? { ...policy.body, links: linksFor(template, policy.body.links) }
    : policy.body

function PolicyDetail({
  realm,
  policy,
  template,
}: {
  realm: string
  policy: Schemas.PolicyResponse
  template: Schemas.TemplateResponse | undefined
}) {
  const navigate = useNavigate()
  const { t } = useTranslation('policy')
  const { mutate: updatePolicy, isPending } = useUpdatePolicy()
  const { mutate: deletePolicy, isPending: isDeleting } = useDeletePolicy()

  const saved = draftOf(policy)
  const savedBody = bodyOf(policy, template)
  const [draft, setDraft] = useState<PolicyDraft>(saved)
  const [body, setBody] = useState(savedBody)
  const check = useCedarCheck(realm, body)
  const source = body.type === 'static' ? body.source : template?.source

  const back = () => navigate(POLICIES_URL(realm))
  const named = isPolicyName(draft.name)
  const dirtyCount = [
    draft.name !== saved.name,
    draft.description !== saved.description,
    draft.enabled !== saved.enabled,
    JSON.stringify(body) !== JSON.stringify(savedBody),
  ].filter(Boolean).length

  const save = () =>
    updatePolicy(
      {
        path: { realm_name: realm, policy_id: policy.id },
        query: {},
        body: {
          ...draft,
          description: draft.description.trim() || null,
          body,
        },
      },
      {
        onSuccess: (updated) => {
          setDraft(draftOf(updated))
          toast.success(t('toast.saved'))
        },
        onError: (error) => toast.error(apiErrorMessage(error)),
      }
    )

  const remove = () =>
    deletePolicy(
      { path: { realm_name: realm, policy_id: policy.id }, query: {} },
      {
        onSuccess: () => {
          toast.success(t('toast.deleted'))
          back()
        },
        onError: (error) => toast.error(apiErrorMessage(error)),
      }
    )

  return (
    <PagePolicyEditor
      backLabel={t('title')}
      title={policy.name}
      sourceTitle={t('form.rule')}
      subtitle={source !== undefined && <EffectStatus effect={effectOf(source)} />}
      draft={draft}
      nameError={named ? undefined : t('form.name.invalid')}
      showSaveBar={dirtyCount > 0}
      canSave={named && check.status === 'valid' && !isPending}
      saveTitle={t('save.title', { count: dirtyCount })}
      saveLabel={t('save.action')}
      notice={policy.managed_by ? t('detail.managed', { manager: policy.managed_by }) : undefined}
      danger={
        <DangerZone
          label={t('delete.label')}
          description={t('delete.description')}
          buttonLabel={t('delete.action')}
          confirmTitle={t('delete.confirm_title', { name: policy.name })}
          confirmDescription={t('delete.confirm_description')}
          resourceName={policy.name}
          pending={isDeleting}
          onConfirm={remove}
        />
      }
      onDraftChange={(change) => setDraft((current) => ({ ...current, ...change }))}
      onBack={back}
      onCancel={() => {
        setDraft(saved)
        setBody(savedBody)
      }}
      onSave={save}
    >
      <PolicyBodyFields body={body} template={template} check={check} onChange={setBody} />
    </PagePolicyEditor>
  )
}
