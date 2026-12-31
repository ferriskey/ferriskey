import { useState } from 'react'
import { useNavigate, useParams } from 'react-router'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import type { Schemas } from '@/api/api.client'
import { useDeletePolicy, useGetPolicy, useUpdatePolicy } from '@/api/policy.api'
import { useCrumbLabel } from '@/components/shell/crumb-store'
import { EmptyState, PageShell } from '@/components/kit'
import { DangerZone } from '@/components/kit/danger-zone'
import { BasicSpinner } from '@/components/ui/spinner'
import { apiErrorMessage } from '@/lib/api-error'
import { POLICIES_URL, type RouterParams } from '@/routes/router'
import { effectOf } from '../policy-effect'
import { isPolicyName } from '../policy-name'
import { CedarEditor } from '../ui/cedar-editor'
import { EffectStatus } from '../ui/effect-status'
import { LinkedPolicyBody } from '../ui/linked-policy-body'
import PagePolicyEditor, { type PolicyDraft } from '../ui/page-policy-editor'
import { useCedarCheck } from './use-cedar-check'

export default function PagePolicyDetailFeature() {
  const { realm_name, policy_id } = useParams<RouterParams>()
  const realm = realm_name ?? 'master'
  const { t } = useTranslation('policy')
  const { data: policy, isLoading } = useGetPolicy({ realm, policyId: policy_id ?? '' })
  useCrumbLabel(policy_id, policy?.name)

  if (isLoading || !policy) {
    return (
      <PageShell>
        {isLoading ? (
          <div className='flex justify-center py-16'>
            <BasicSpinner />
          </div>
        ) : (
          <EmptyState label={t('detail.not_found.title')} hint={t('detail.not_found.hint')} />
        )}
      </PageShell>
    )
  }

  return <PolicyDetail key={policy.id} realm={realm} policy={policy} />
}

const draftOf = (policy: Schemas.PolicyResponse): PolicyDraft => ({
  name: policy.name,
  description: policy.description ?? '',
  enabled: policy.enabled,
})

function PolicyDetail({ realm, policy }: { realm: string; policy: Schemas.PolicyResponse }) {
  const navigate = useNavigate()
  const { t } = useTranslation('policy')
  const { mutate: updatePolicy, isPending } = useUpdatePolicy()
  const { mutate: deletePolicy, isPending: isDeleting } = useDeletePolicy()

  const saved = draftOf(policy)
  const savedSource = policy.body.type === 'static' ? policy.body.source : undefined
  const [draft, setDraft] = useState<PolicyDraft>(saved)
  const [source, setSource] = useState(savedSource)
  const check = useCedarCheck(realm, source)

  const back = () => navigate(POLICIES_URL(realm))
  const named = isPolicyName(draft.name)
  const dirtyCount = [
    draft.name !== saved.name,
    draft.description !== saved.description,
    draft.enabled !== saved.enabled,
    source !== savedSource,
  ].filter(Boolean).length

  const save = () =>
    updatePolicy(
      {
        path: { realm_name: realm, policy_id: policy.id },
        query: {},
        body: {
          name: draft.name,
          description: draft.description.trim() || null,
          enabled: draft.enabled,
          body: source === undefined ? policy.body : { type: 'static', source },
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
      title={policy.name}
      subtitle={source !== undefined && <EffectStatus effect={effectOf(source)} />}
      draft={draft}
      nameError={named ? undefined : t('form.name.invalid')}
      showSaveBar={dirtyCount > 0}
      canSave={named && (source === undefined || check.status === 'valid') && !isPending}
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
        setSource(savedSource)
      }}
      onSave={save}
    >
      {policy.body.type === 'static' ? (
        <CedarEditor
          label={t('editor.policy_label')}
          value={source ?? ''}
          onChange={setSource}
          check={check}
        />
      ) : (
        <LinkedPolicyBody body={policy.body} />
      )}
    </PagePolicyEditor>
  )
}
