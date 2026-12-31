import { Outlet, useParams } from 'react-router'
import { useTranslation } from 'react-i18next'
import { EmptyState, PageShell } from '@/components/kit'
import { useGetPolicyState } from '@/api/policy.api'
import type { RouterParams } from '@/routes/router'

const NOT_FOUND = 404

/** The policy routes only exist on a server started with `AUTHZ_ENABLED`. */
export default function PoliciesAvailability() {
  const { realm_name } = useParams<RouterParams>()
  const { t } = useTranslation('policy')
  const { error } = useGetPolicyState({ realm: realm_name ?? 'master' })
  const status = (error as { status?: number } | null)?.status

  if (status !== NOT_FOUND) return <Outlet />

  return (
    <PageShell>
      <EmptyState label={t('unavailable.title')} hint={t('unavailable.hint')} />
    </PageShell>
  )
}
