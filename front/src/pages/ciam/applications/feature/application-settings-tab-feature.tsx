import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useNavigate } from 'react-router'
import { toast } from 'sonner'
import { useDeleteClient, useGetClient, useUpdateClient } from '@/api/client.api'
import { useCreateRedirectUri, useDeleteRedirectUri } from '@/api/redirect_uris.api'
import { useCreateWebOrigin, useDeleteWebOrigin, useGetWebOrigins } from '@/api/web_origins.api'
import { DERIVED_ORIGIN_SENTINEL, isWebOriginValue } from '@/lib/web-origin'
import { sessionLifetimeErrors, updateClientSchema } from '@/pages/iam/client/schemas/update-client.schema'
import type { Schemas } from '@/api/api.client'
import { CONSOLE_APPLICATIONS_URL } from '../application-routes'
import ApplicationSettingsTab, {
  type ApplicationSettingsDraft,
} from '../ui/application-settings-tab'

type Client = Schemas.Client
import { apiErrorMessage } from '@/lib/api-error'

const CONSOLE_NAMESPACES = ['console', 'client'] as const

const CALLBACK_PATTERN = /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\/.+/

interface Draft extends ApplicationSettingsDraft {
  key: string
}

const pristineDraft = (application: Client): Draft => ({
  key: application.id,
  name: application.name ?? '',
  enabled: application.enabled ?? false,
  directAccessGrants: application.direct_access_grants_enabled ?? false,
  deviceCodeGrant: application.oauth_device_code_grant_enabled ?? false,
  requirePkce: application.require_pkce ?? false,
  accessTokenLifetime: application.access_token_lifetime ?? null,
  refreshTokenLifetime: application.refresh_token_lifetime ?? null,
  idTokenLifetime: application.id_token_lifetime ?? null,
  temporaryTokenLifetime: application.temporary_token_lifetime ?? null,
  ssoSessionIdleTimeout: application.sso_session_idle_timeout ?? null,
  ssoSessionMaxLifespan: application.sso_session_max_lifespan ?? null,
  offlineSessionIdleTimeout: application.offline_session_idle_timeout ?? null,
  offlineSessionMaxLifespan: application.offline_session_max_lifespan ?? null,
})

export interface ApplicationSettingsTabFeatureProps {
  application: Client
  realm: string
}

export default function ApplicationSettingsTabFeature({
  application,
  realm,
}: ApplicationSettingsTabFeatureProps) {
  const { t } = useTranslation(CONSOLE_NAMESPACES)
  const navigate = useNavigate()

  const { refetch } = useGetClient({ realm, clientId: application.id })
  const { mutate: updateClient } = useUpdateClient()
  const { mutateAsync: deleteClient } = useDeleteClient()

  const { mutateAsync: createRedirectUri } = useCreateRedirectUri()
  const { mutateAsync: deleteRedirectUri } = useDeleteRedirectUri()

  const { data: webOrigins = [] } = useGetWebOrigins({ realmName: realm, clientId: application.id })
  const { mutateAsync: createWebOrigin } = useCreateWebOrigin()
  const { mutateAsync: deleteWebOrigin } = useDeleteWebOrigin()

  const pristine = pristineDraft(application)
  const [draft, setDraft] = useState<Draft>(pristine)
  const [touched, setTouched] = useState<Set<keyof ApplicationSettingsDraft>>(() => new Set())
  const [callbackError, setCallbackError] = useState<string>()
  const [originError, setOriginError] = useState<string>()

  if (draft.key !== application.id) {
    setDraft(pristine)
    setTouched(new Set())
  }

  const current = draft.key === application.id ? draft : pristine

  const onDraftChange = (patch: Partial<ApplicationSettingsDraft>) => {
    setDraft((d) => ({ ...d, ...patch }))
    setTouched((prev) => {
      const next = new Set(prev)
      for (const key of Object.keys(patch) as (keyof ApplicationSettingsDraft)[]) {
        next.add(key)
      }
      return next
    })
  }

  const parsed = updateClientSchema.safeParse({
    ...current,
    clientId: application.client_id,
  })
  const errors = parsed.success
    ? {}
    : {
        name: parsed.error.issues.find((i) => i.path[0] === 'name')?.message,
        ...sessionLifetimeErrors(parsed.error),
      }

  const dirtyKeys = (Object.keys(pristine) as (keyof Draft)[]).filter(
    (key) => key !== 'key' && current[key] !== pristine[key]
  )

  const save = () => {
    if (!parsed.success) return

    updateClient(
      {
        body: {
          client_id: application.client_id,
          name: current.name,
          enabled: current.enabled,
          direct_access_grants_enabled: current.directAccessGrants,
          oauth_device_code_grant_enabled: current.deviceCodeGrant,
          require_pkce: current.requirePkce,
          access_token_lifetime: current.accessTokenLifetime,
          refresh_token_lifetime: current.refreshTokenLifetime,
          id_token_lifetime: current.idTokenLifetime,
          temporary_token_lifetime: current.temporaryTokenLifetime,
          ...(touched.has('ssoSessionIdleTimeout') && {
            sso_session_idle_timeout: current.ssoSessionIdleTimeout,
          }),
          ...(touched.has('ssoSessionMaxLifespan') && {
            sso_session_max_lifespan: current.ssoSessionMaxLifespan,
          }),
          ...(touched.has('offlineSessionIdleTimeout') && {
            offline_session_idle_timeout: current.offlineSessionIdleTimeout,
          }),
          ...(touched.has('offlineSessionMaxLifespan') && {
            offline_session_max_lifespan: current.offlineSessionMaxLifespan,
          }),
        },
        path: { client_id: application.id, realm_name: realm },
      },
      {
        onSuccess: () => setTouched(new Set()),
      }
    )
  }

  const handleDelete = async () => {
    const deleted = await deleteClient({
      path: { client_id: application.id, realm_name: realm },
    })
      .then(() => true)
      .catch(() => false)

    if (deleted) {
      toast.success(t('applications.settings.toast.deleted'))
      navigate(CONSOLE_APPLICATIONS_URL(realm))
    }
  }

  const redirectUris = application.redirect_uris ?? []

  const handleCallbacksChange = async (next: string[]) => {
    const added = next.find((value) => !redirectUris.some((uri) => uri.value === value))
    const removed = redirectUris.find((uri) => !next.includes(uri.value))

    if (added !== undefined) {
      if (!CALLBACK_PATTERN.test(added.trim())) {
        setCallbackError(t('applications.settings.validation.callback_format'))
        return
      }
      setCallbackError(undefined)
      try {
        await createRedirectUri({
          realmName: realm,
          clientId: application.id,
          payload: { value: added.trim() },
        })
        await refetch()
        toast.success(t('applications.settings.toast.callback_added'))
      } catch (error) {
        toast.error(
          apiErrorMessage(error, t('applications.settings.toast.callback_add_failed'))
        )
      }
      return
    }

    if (removed) {
      try {
        await deleteRedirectUri({
          realmName: realm,
          clientId: application.id,
          redirectUriId: removed.id,
        })
        await refetch()
        toast.success(t('applications.settings.toast.callback_removed'))
      } catch (error) {
        toast.error(
          apiErrorMessage(error, t('applications.settings.toast.callback_remove_failed'))
        )
      }
    }
  }

  const handleOriginsChange = async (next: string[]) => {
    const added = next.find((value) => !webOrigins.some((origin) => origin.value === value))
    const removed = webOrigins.find((origin) => !next.includes(origin.value))

    if (added !== undefined) {
      if (!isWebOriginValue(added)) {
        setOriginError(
          t('applications.settings.validation.origin_format', {
            sentinel: DERIVED_ORIGIN_SENTINEL,
          })
        )
        return
      }
      setOriginError(undefined)
      try {
        await createWebOrigin({
          realmName: realm,
          clientId: application.id,
          payload: { value: added.trim() },
        })
        toast.success(t('applications.settings.toast.origin_added'))
      } catch (error) {
        toast.error(apiErrorMessage(error, t('applications.settings.toast.origin_add_failed')))
      }
      return
    }

    if (removed) {
      try {
        await deleteWebOrigin({
          realmName: realm,
          clientId: application.id,
          webOriginId: removed.id,
        })
        toast.success(t('applications.settings.toast.origin_removed'))
      } catch (error) {
        toast.error(
          apiErrorMessage(error, t('applications.settings.toast.origin_remove_failed'))
        )
      }
    }
  }

  return (
    <ApplicationSettingsTab
      application={application}
      draft={current}
      errors={errors}
      dirtyCount={dirtyKeys.length}
      callbacks={redirectUris.map((uri) => uri.value)}
      callbackError={callbackError}
      origins={webOrigins.map((origin) => origin.value)}
      originError={originError}
      onDraftChange={onDraftChange}
      onCallbacksChange={(next) => void handleCallbacksChange(next)}
      onOriginsChange={(next) => void handleOriginsChange(next)}
      onDiscard={() => {
        setDraft(pristine)
        setTouched(new Set())
      }}
      onSave={save}
      onDelete={() => void handleDelete()}
    />
  )
}
