import { useState } from 'react'
import { useNavigate, useParams } from 'react-router'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import { useCreatePolicy } from '@/api/policy.api'
import { apiErrorMessage } from '@/lib/api-error'
import { POLICIES_URL, type RouterParams } from '@/routes/router'
import { isPolicyName } from '../policy-name'
import { CedarEditor } from '../ui/cedar-editor'
import PagePolicyEditor, { type PolicyDraft } from '../ui/page-policy-editor'
import { useCedarCheck } from './use-cedar-check'

const STARTER = `permit (
  principal,
  action,
  resource
);
`

export default function PageCreatePolicyFeature() {
  const { realm_name } = useParams<RouterParams>()
  const realm = realm_name ?? 'master'
  const navigate = useNavigate()
  const { t } = useTranslation('policy')
  const { mutate: createPolicy, isPending } = useCreatePolicy()

  // Starts disabled: the starter policy allows everything.
  const [draft, setDraft] = useState<PolicyDraft>({ name: '', description: '', enabled: false })
  const [source, setSource] = useState(STARTER)
  const check = useCedarCheck(realm, source)

  const back = () => navigate(POLICIES_URL(realm))
  const named = isPolicyName(draft.name)

  const save = () =>
    createPolicy(
      {
        path: { realm_name: realm },
        query: {},
        body: {
          name: draft.name,
          description: draft.description.trim() || null,
          enabled: draft.enabled,
          body: { type: 'static', source },
        },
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
      title={t('create.title')}
      subtitle={t('create.description')}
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
      <CedarEditor
        label={t('editor.policy_label')}
        value={source}
        onChange={setSource}
        check={check}
      />
    </PagePolicyEditor>
  )
}
