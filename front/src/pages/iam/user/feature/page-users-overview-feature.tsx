import { useState } from 'react'
import { useNavigate, useParams } from 'react-router'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { useGetUsers, useUnlockUser, useUserCount, type UsersQuery } from '@/api/user.api'
import { usePagedListing } from '@/components/kit'
import { apiErrorMessage } from '@/lib/api-error'
import type { RouterParams } from '@/routes/router'
import { USERS_URL } from '@/routes/router'
import type { Schemas } from '@/api/api.client'
import PageUsersOverview from '../ui/page-users-overview'

type User = Schemas.User

const UNVERIFIED_PREVIEW = 5

const USER_FILTER_KEYS = [
  'search',
  'enabled',
  'email_verified',
  'service_account',
  'role_id',
  'created_from',
  'created_to',
] as const

export default function PageUsersOverviewFeature() {
  const { t } = useTranslation('user')
  const { realm_name } = useParams<RouterParams>()
  const navigate = useNavigate()
  const realm = realm_name ?? 'master'

  const listing = usePagedListing(USER_FILTER_KEYS)
  const { data: usersResponse, isLoading } = useGetUsers({
    realm,
    query: listing.apiQuery as UsersQuery,
    keepPrevious: true,
  })
  const { mutateAsync: unlockUserAsync } = useUnlockUser()
  const [unlockingUserIds, setUnlockingUserIds] = useState<ReadonlySet<string>>(() => new Set())

  const handleUnlock = async (user: User) => {
    if (unlockingUserIds.has(user.id)) return
    setUnlockingUserIds((prev) => new Set(prev).add(user.id))
    try {
      await unlockUserAsync({ path: { realm_name: realm, user_id: user.id } })
      toast.success(t('detail.toast.unlocked'))
    } catch (error) {
      toast.error(apiErrorMessage(error, t('detail.toast.unlock_failed')))
    } finally {
      setUnlockingUserIds((prev) => {
        if (!prev.has(user.id)) return prev
        const next = new Set(prev)
        next.delete(user.id)
        return next
      })
    }
  }

  const total = useUserCount({ realm })
  const enabled = useUserCount({ realm, filter: { enabled: true } })
  const disabled = useUserCount({ realm, filter: { enabled: false } })
  const verified = useUserCount({ realm, filter: { email_verified: true } })
  const { data: unverifiedResponse } = useGetUsers({
    realm,
    query: { email_verified: false, service_account: false, limit: UNVERIFIED_PREVIEW },
  })

  return (
    <PageUsersOverview
      users={usersResponse?.data ?? []}
      pagination={usersResponse?.metadata}
      listing={listing}
      isLoading={isLoading}
      counts={{
        total: total.count,
        enabled: enabled.count,
        disabled: disabled.count,
        verified: verified.count,
      }}
      unverified={{
        total: unverifiedResponse?.metadata.total ?? 0,
        names: (unverifiedResponse?.data ?? []).map((user) => user.username),
      }}
      userHref={(user: User) => `${USERS_URL(realm)}/${user.id}/overview`}
      onCreate={() => navigate(`${USERS_URL(realm)}/create`)}
      onUnlock={handleUnlock}
      unlockingUserIds={unlockingUserIds}
    />
  )
}
