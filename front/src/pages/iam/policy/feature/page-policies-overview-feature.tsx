import { useMemo, useState } from 'react'
import { useParams } from 'react-router'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import { useGetPolicies, useGetPolicyState, useSetPolicyState } from '@/api/policy.api'
import { apiErrorMessage } from '@/lib/api-error'
import { POLICIES_URL, type RouterParams } from '@/routes/router'
import { effectOf } from '../policy-effect'
import { countPolicies, filterPolicies, type PolicyFilter } from '../policy-filter'
import PagePoliciesOverview from '../ui/page-policies-overview'

export default function PagePoliciesOverviewFeature() {
  const { realm_name } = useParams<RouterParams>()
  const realm = realm_name ?? 'master'
  const { t } = useTranslation('policy')
  const [search, setSearch] = useState('')
  const [filter, setFilter] = useState<PolicyFilter>('all')

  const { data: state } = useGetPolicyState({ realm })
  const { data: policies, isLoading, error } = useGetPolicies({ realm })
  const { mutate: setState } = useSetPolicyState()

  const rows = useMemo(
    () =>
      (policies ?? []).map((policy) => ({
        policy,
        effect: policy.body.type === 'static' ? effectOf(policy.body.source) : undefined,
      })),
    [policies]
  )

  const changeAnswering = (enabled: boolean) =>
    setState(
      { path: { realm_name: realm }, body: { enabled } },
      {
        onSuccess: () => toast.success(enabled ? t('state.toast.on') : t('state.toast.off')),
        onError: (cause) => toast.error(apiErrorMessage(cause)),
      }
    )

  return (
    <PagePoliciesOverview
      rows={filterPolicies(rows, filter, search)}
      counts={countPolicies(rows)}
      isLoading={isLoading}
      loadError={error ? apiErrorMessage(error) : undefined}
      search={search}
      filter={filter}
      answering={state?.enabled}
      onSearchChange={setSearch}
      onFilterChange={setFilter}
      onAnsweringChange={changeAnswering}
      policyHref={(policy) => `${POLICIES_URL(realm)}/${policy.id}`}
      createHref={`${POLICIES_URL(realm)}/create`}
    />
  )
}
