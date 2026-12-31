import { useState } from 'react'
import { useNavigate, useParams } from 'react-router'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import { useCreatePolicyTemplate } from '@/api/policy.api'
import { POLICY_TEMPLATES_URL, type RouterParams } from '@/routes/router'
import { isPolicyName } from '../policy-name'
import { slotsOf } from '../template-slots'
import { CedarEditor, type CedarCheck } from '../ui/cedar-editor'
import PagePolicyEditor, { type PolicyDraft } from '../ui/page-policy-editor'
import { refusedCheck } from './refused-check'

const STARTER = `permit (
  principal in ?principal,
  action,
  resource
);
`

export default function PageCreateTemplateFeature() {
  const { realm_name } = useParams<RouterParams>()
  const realm = realm_name ?? 'master'
  const navigate = useNavigate()
  const { t } = useTranslation('policy')
  const { mutate: createTemplate, isPending, error, reset } = useCreatePolicyTemplate()
  const [draft, setDraft] = useState<PolicyDraft>({ name: '', description: '' })
  const [source, setSource] = useState(STARTER)

  const back = () => navigate(POLICY_TEMPLATES_URL(realm))
  const named = isPolicyName(draft.name)

  const check: CedarCheck = error ? refusedCheck(error) : { status: 'idle' }

  const save = () =>
    createTemplate(
      {
        path: { realm_name: realm },
        body: { name: draft.name, description: draft.description.trim() || null, source },
      },
      {
        onSuccess: (template) => {
          toast.success(t('template.toast.created'))
          navigate(`${POLICY_TEMPLATES_URL(realm)}/${template.id}`)
        },
      }
    )

  return (
    <PagePolicyEditor
      backLabel={t('tabs.templates')}
      title={t('template.create.title')}
      subtitle={t('template.create.description')}
      sourceTitle={t('template.source')}
      draft={draft}
      nameError={draft.name && !named ? t('form.name.invalid') : undefined}
      showSaveBar={draft.name !== ''}
      canSave={named && slotsOf(source).length > 0 && !isPending}
      saveTitle={t('template.create.title')}
      saveLabel={t('template.create.save')}
      onDraftChange={(change) => {
        reset()
        setDraft((current) => ({ ...current, ...change }))
      }}
      onBack={back}
      onCancel={back}
      onSave={save}
    >
      <CedarEditor
        label={t('template.editor_label')}
        value={source}
        onChange={(value) => {
          reset()
          setSource(value)
        }}
        check={check}
        idleLabel={slotsOf(source).length > 0 ? t('template.idle') : t('template.no_slot')}
      />
    </PagePolicyEditor>
  )
}
