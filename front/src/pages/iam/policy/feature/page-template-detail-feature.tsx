import { useState } from 'react'
import { Link, useNavigate, useParams } from 'react-router'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import type { Schemas } from '@/api/api.client'
import {
  useDeletePolicyTemplate,
  useGetPolicies,
  useGetPolicyTemplate,
  useUpdatePolicyTemplate,
} from '@/api/policy.api'
import { useCrumbLabel } from '@/components/shell/crumb-store'
import { EmptyState, PageShell } from '@/components/kit'
import { Button } from '@/components/kit/button'
import { DangerZone } from '@/components/kit/danger-zone'
import { BasicSpinner } from '@/components/ui/spinner'
import { apiErrorMessage } from '@/lib/api-error'
import { POLICIES_URL, POLICY_TEMPLATES_URL, type RouterParams } from '@/routes/router'
import { effectOf } from '../policy-effect'
import { isPolicyName } from '../policy-name'
import { countPoliciesOf, slotsOf } from '../template-slots'
import { CedarEditor, type CedarCheck } from '../ui/cedar-editor'
import { EffectStatus } from '../ui/effect-status'
import PagePolicyEditor, { type PolicyDraft } from '../ui/page-policy-editor'
import { refusedCheck } from './refused-check'

export default function PageTemplateDetailFeature() {
  const { realm_name, template_id } = useParams<RouterParams>()
  const realm = realm_name ?? 'master'
  const { t } = useTranslation('policy')
  const { data: template, isLoading } = useGetPolicyTemplate({ realm, templateId: template_id })
  useCrumbLabel(template_id, template?.name)

  if (isLoading || !template) {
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

  return <TemplateDetail key={template.id} realm={realm} template={template} />
}

const draftOf = (template: Schemas.TemplateResponse): PolicyDraft => ({
  name: template.name,
  description: template.description ?? '',
})

function TemplateDetail({
  realm,
  template,
}: {
  realm: string
  template: Schemas.TemplateResponse
}) {
  const navigate = useNavigate()
  const { t } = useTranslation('policy')
  const { data: policies } = useGetPolicies({ realm })
  const { mutate: updateTemplate, isPending, error, reset } = useUpdatePolicyTemplate()
  const { mutate: deleteTemplate, isPending: isDeleting } = useDeletePolicyTemplate()

  const saved = draftOf(template)
  const [draft, setDraft] = useState<PolicyDraft>(saved)
  const [source, setSource] = useState(template.source)

  const back = () => navigate(POLICY_TEMPLATES_URL(realm))
  const named = isPolicyName(draft.name)
  const hasSlot = slotsOf(source).length > 0
  const policyCount = countPoliciesOf(template.id, policies ?? [])
  const dirtyCount = [
    draft.name !== saved.name,
    draft.description !== saved.description,
    source !== template.source,
  ].filter(Boolean).length

  const check: CedarCheck = error ? refusedCheck(error) : { status: dirtyCount > 0 ? 'idle' : 'valid' }

  const save = () =>
    updateTemplate(
      {
        path: { realm_name: realm, template_id: template.id },
        body: { name: draft.name, description: draft.description.trim() || null, source },
      },
      {
        onSuccess: (updated) => {
          setDraft(draftOf(updated))
          toast.success(t('template.toast.saved'))
        },
      }
    )

  const remove = () =>
    deleteTemplate(
      { path: { realm_name: realm, template_id: template.id } },
      {
        onSuccess: () => {
          toast.success(t('template.toast.deleted'))
          back()
        },
        onError: (cause) => toast.error(apiErrorMessage(cause)),
      }
    )

  return (
    <PagePolicyEditor
      backLabel={t('tabs.templates')}
      title={template.name}
      subtitle={<EffectStatus effect={effectOf(source)} />}
      action={
        <Button variant='outline' asChild>
          <Link to={`${POLICIES_URL(realm)}/create?template=${template.id}`}>
            {t('template.use')}
          </Link>
        </Button>
      }
      sourceTitle={t('template.source')}
      draft={draft}
      nameError={named ? undefined : t('form.name.invalid')}
      showSaveBar={dirtyCount > 0}
      canSave={named && hasSlot && !isPending}
      saveTitle={t('save.title', { count: dirtyCount })}
      saveLabel={t('save.action')}
      notice={policyCount > 0 ? t('template.used_by', { count: policyCount }) : undefined}
      danger={
        <DangerZone
          label={t('template.delete.label')}
          description={t('template.delete.description')}
          buttonLabel={t('delete.action')}
          confirmTitle={t('delete.confirm_title', { name: template.name })}
          confirmDescription={t('template.delete.confirm_description')}
          resourceName={template.name}
          disabled={policyCount > 0}
          pending={isDeleting}
          onConfirm={remove}
        />
      }
      onDraftChange={(change) => {
        reset()
        setDraft((current) => ({ ...current, ...change }))
      }}
      onBack={back}
      onCancel={() => {
        reset()
        setDraft(saved)
        setSource(template.source)
      }}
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
        idleLabel={hasSlot ? t('template.idle') : t('template.no_slot')}
      />
    </PagePolicyEditor>
  )
}
