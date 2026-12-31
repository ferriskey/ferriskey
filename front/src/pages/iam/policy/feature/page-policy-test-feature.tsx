import { useState } from 'react'
import { useParams } from 'react-router'
import { useGetUserOrganizations } from '@/api/organization.api'
import { useGetPolicies, useGetPolicySchema, useSimulatePolicies } from '@/api/policy.api'
import { useGetUser, useGetUserRoles } from '@/api/user.api'
import { apiErrorMessage, apiErrorPayload } from '@/lib/api-error'
import { POLICIES_URL, type RouterParams } from '@/routes/router'
import { cedarIssueOf } from '../cedar-issue'
import { actionsOf, entityTypesOf } from '../schema-names'
import { parseJsonObject, simulatedUser } from '../simulation'
import PagePolicyTest, { type TestDraft } from '../ui/page-policy-test'

const EMPTY: TestDraft = {
  userId: undefined,
  action: '',
  resourceType: '',
  resourceId: '',
  resourceProperties: '',
  context: '',
}

/** What the engine says of a refused request, more precise than the text of the error code. */
const refusalOf = (error: unknown) => {
  const payload = apiErrorPayload(error)
  return cedarIssueOf(payload?.errors)?.message ?? payload?.message ?? apiErrorMessage(error)
}

export default function PagePolicyTestFeature() {
  const { realm_name } = useParams<RouterParams>()
  const realm = realm_name ?? 'master'
  const [draft, setDraft] = useState<TestDraft>(EMPTY)

  const { schema } = useGetPolicySchema({ realm })
  const { data: policies } = useGetPolicies({ realm })
  const { data: user } = useGetUser({ realm, userId: draft.userId })
  const { data: roles } = useGetUserRoles({ realm, userId: draft.userId ?? '' })
  const { data: organizations } = useGetUserOrganizations({ realm, userId: draft.userId })
  const { mutate: simulate, data: result, error, isPending, reset } = useSimulatePolicies()

  const properties = parseJsonObject(draft.resourceProperties)
  const context = parseJsonObject(draft.context)
  const subject =
    draft.userId && user && roles && organizations
      ? simulatedUser(
          user.data,
          roles.data.map(({ id }) => id),
          organizations.map(({ organization_id }) => organization_id)
        )
      : undefined
  const ready =
    subject && properties && context && draft.action && draft.resourceType && draft.resourceId

  const run = () => {
    if (!ready) return
    simulate({
      path: { realm_name: realm },
      body: {
        request: {
          subject,
          action: { name: draft.action },
          resource: { type: draft.resourceType, id: draft.resourceId, properties },
          context,
        },
      },
    })
  }

  const decidedBy = (result?.context?.reason_admin.policies ?? []).map((name) => {
    const policy = policies?.find((candidate) => candidate.name === name)
    return { name, href: policy && `${POLICIES_URL(realm)}/${policy.id}` }
  })

  return (
    <PagePolicyTest
      draft={draft}
      actions={schema ? actionsOf(schema.source) : []}
      resourceTypes={schema ? entityTypesOf(schema.namespace, schema.source) : []}
      propertiesInvalid={!properties}
      contextInvalid={!context}
      canRun={Boolean(ready) && !isPending}
      outcome={result && { allowed: result.decision, decidedBy }}
      error={error ? refusalOf(error) : undefined}
      onDraftChange={(change) => {
        reset()
        setDraft((current) => ({ ...current, ...change }))
      }}
      onRun={run}
    />
  )
}
