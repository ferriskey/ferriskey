import { useMemo, useState } from 'react'
import { useParams } from 'react-router'
import { useGetPolicies, useGetPolicyTemplates } from '@/api/policy.api'
import { apiErrorMessage } from '@/lib/api-error'
import { POLICY_TEMPLATES_URL, type RouterParams } from '@/routes/router'
import { effectOf } from '../policy-effect'
import { countPoliciesOf, slotsOf } from '../template-slots'
import PageTemplatesOverview from '../ui/page-templates-overview'

export default function PageTemplatesOverviewFeature() {
  const { realm_name } = useParams<RouterParams>()
  const realm = realm_name ?? 'master'
  const [search, setSearch] = useState('')
  const { data: templates, isLoading, error } = useGetPolicyTemplates({ realm })
  const { data: policies } = useGetPolicies({ realm })

  const rows = useMemo(() => {
    const needle = search.trim().toLowerCase()
    return (templates ?? [])
      .filter(({ name, description }) =>
        `${name}\n${description ?? ''}`.toLowerCase().includes(needle)
      )
      .map((template) => ({
        template,
        effect: effectOf(template.source),
        slots: slotsOf(template.source),
        policyCount: countPoliciesOf(template.id, policies ?? []),
      }))
  }, [templates, policies, search])

  return (
    <PageTemplatesOverview
      rows={rows}
      isLoading={isLoading}
      loadError={error ? apiErrorMessage(error) : undefined}
      search={search}
      onSearchChange={setSearch}
      templateHref={(template) => `${POLICY_TEMPLATES_URL(realm)}/${template.id}`}
      createHref={`${POLICY_TEMPLATES_URL(realm)}/create`}
    />
  )
}
