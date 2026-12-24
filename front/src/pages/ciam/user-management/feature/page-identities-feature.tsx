import { useState } from 'react'
import { useNavigate, useParams } from 'react-router'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { useGetUsers, useUnlockUser, useUserCount, type UsersFilter, type UsersQuery } from '@/api/user.api'
import { usePagedListing } from '@/components/kit'
import { apiErrorMessage } from '@/lib/api-error'
import type { RouterParams } from '@/routes/router'
import type { Schemas } from '@/api/api.client'
import { CONSOLE_IDENTITIES_URL, CONSOLE_IDENTITY_URL } from '../urls'
import PageIdentities from '../ui/page-identities'

type User = Schemas.User

const IDENTITIES: UsersFilter = { service_account: false }

const IDENTITY_FILTER_KEYS = [
  'search',
  'enabled',
  'email_verified',
  'role_id',
  'created_from',
  'created_to',
] as const

export default function PageIdentitiesFeature() {
  const { t } = useTranslation('user')
  const { realm_name } = useParams<RouterParams>()
  const navigate = useNavigate()
  const realm = realm_name ?? 'master'

  const listing = usePagedListing(IDENTITY_FILTER_KEYS)
  const { data: usersResponse, isLoading } = useGetUsers({
    realm,
    query: { ...(listing.apiQuery as UsersQuery), ...IDENTITIES },
    keepPrevious: true,
  })
  const { mutateAsync: unlockUserAsync } = useUnlockUser()
  const [unlockingUserIds, setUnlockingUserIds] = useState<ReadonlySet<string>>(() => new Set())

  const handleUnlock = async (identity: User) => {
    if (unlockingUserIds.has(identity.id)) return
    setUnlockingUserIds((prev) => new Set(prev).add(identity.id))
    try {
      await unlockUserAsync({ path: { realm_name: realm, user_id: identity.id } })
      toast.success(t('detail.toast.unlocked'))
    } catch (error) {
      toast.error(apiErrorMessage(error, t('detail.toast.unlock_failed')))
    } finally {
      setUnlockingUserIds((prev) => {
        if (!prev.has(identity.id)) return prev
        const next = new Set(prev)
        next.delete(identity.id)
        return next
      })
    }
  }

  const total = useUserCount({ realm, filter: IDENTITIES })
  const verified = useUserCount({ realm, filter: { ...IDENTITIES, email_verified: true } })
  const disabled = useUserCount({ realm, filter: { ...IDENTITIES, enabled: false } })
  const active = useUserCount({ realm, filter: { ...IDENTITIES, enabled: true } })

  const identities = usersResponse?.data ?? []
  const firstPending = identities.find((user) => user.required_actions.length > 0)

  return (
    <PageIdentities
      identities={identities}
      pagination={usersResponse?.metadata}
      listing={listing}
      isLoading={isLoading}
      counts={{
        total: total.count,
        verified: verified.count,
        disabled: disabled.count,
        active: active.count,
      }}
      identityHref={(identity: User) => `${CONSOLE_IDENTITY_URL(realm, identity.id)}/overview`}
      onCreate={() => navigate(`${CONSOLE_IDENTITIES_URL(realm)}/create`)}
      onReviewPending={() => {
        if (!firstPending) return
        navigate(`${CONSOLE_IDENTITY_URL(realm, firstPending.id)}/overview`)
      }}
      onUnlock={handleUnlock}
      unlockingUserIds={unlockingUserIds}
    />
  )
}
