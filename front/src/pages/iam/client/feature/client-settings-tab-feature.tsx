import { useState } from 'react'
import { useNavigate } from 'react-router'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { useDeleteClient, useGetClient, useUpdateClient } from '@/api/client.api'
import { useCreateRedirectUri, useDeleteRedirectUri } from '@/api/redirect_uris.api'
import { useCreateWebOrigin, useDeleteWebOrigin, useGetWebOrigins } from '@/api/web_origins.api'
import {
  useCreatePostLogoutRedirectUri,
  useDeletePostLogoutRedirectUri,
  useGetPostLogoutRedirectUris,
} from '@/api/post_logout_redirect_uris.api'
import { DERIVED_ORIGIN_SENTINEL, isWebOriginValue } from '@/lib/web-origin'
import { sessionLifetimeErrors, updateClientSchema } from '@/pages/iam/client/schemas/update-client.schema'
import { CLIENTS_URL } from '@/routes/router'
import type { Schemas } from '@/api/api.client'
import { apiErrorMessage, validationErrorsFrom } from '@/lib/api-error'
import ClientSettingsTab, {
  type ClientSettingsDraft,
  type ClientSettingsTabProps,
} from '../ui/client-settings-tab'

type Client = Schemas.Client

interface Draft extends ClientSettingsDraft {
  key: string
}

const pristineDraft = (client: Client): Draft => ({
  key: client.id,
  name: client.name ?? '',
  clientId: client.client_id ?? '',
  enabled: client.enabled ?? false,
  directAccessGrants: client.direct_access_grants_enabled ?? false,
  deviceCodeGrant: client.oauth_device_code_grant_enabled ?? false,
  tokenExchange: client.token_exchange_enabled ?? false,
  requirePkce: client.require_pkce ?? false,
  requirePushedAuthorizationRequests: client.require_pushed_authorization_requests ?? false,
  accessTokenLifetime: client.access_token_lifetime ?? null,
  refreshTokenLifetime: client.refresh_token_lifetime ?? null,
  idTokenLifetime: client.id_token_lifetime ?? null,
  temporaryTokenLifetime: client.temporary_token_lifetime ?? null,
  ssoSessionIdleTimeout: client.sso_session_idle_timeout ?? null,
  ssoSessionMaxLifespan: client.sso_session_max_lifespan ?? null,
  offlineSessionIdleTimeout: client.offline_session_idle_timeout ?? null,
  offlineSessionMaxLifespan: client.offline_session_max_lifespan ?? null,
  backchannelLogoutUri: client.backchannel_logout_uri ?? '',
  backchannelLogoutSessionRequired: client.backchannel_logout_session_required ?? true,
})

export interface ClientSettingsTabFeatureProps {
  client: Client
  realm: string
}

export default function ClientSettingsTabFeature({ client, realm }: ClientSettingsTabFeatureProps) {
  const navigate = useNavigate()
  const { t } = useTranslation('client')

  const { refetch } = useGetClient({ realm, clientId: client.id })
  const { mutate: updateClient } = useUpdateClient()
  const { mutateAsync: deleteClient } = useDeleteClient()

  const { mutateAsync: createRedirectUri } = useCreateRedirectUri()
  const { mutateAsync: deleteRedirectUri } = useDeleteRedirectUri()

  const { data: webOrigins = [] } = useGetWebOrigins({ realmName: realm, clientId: client.id })
  const { mutateAsync: createWebOrigin } = useCreateWebOrigin()
  const { mutateAsync: deleteWebOrigin } = useDeleteWebOrigin()

  const { data: postLogoutUris = [] } = useGetPostLogoutRedirectUris({
    realmName: realm,
    clientId: client.id,
  })
  const { mutateAsync: createPostLogoutUri } = useCreatePostLogoutRedirectUri()
  const { mutateAsync: deletePostLogoutUri } = useDeletePostLogoutRedirectUri()

  const pristine = pristineDraft(client)
  const [draft, setDraft] = useState<Draft>(pristine)
  const [touched, setTouched] = useState<Set<keyof ClientSettingsDraft>>(() => new Set())
  const [redirectUriError, setRedirectUriError] = useState<string>()
  const [webOriginError, setWebOriginError] = useState<string>()
  const [postLogoutRedirectUriError, setPostLogoutRedirectUriError] = useState<string>()
  const [serverBackchannelError, setServerBackchannelError] = useState<string>()

  if (draft.key !== client.id) {
    setDraft(pristine)
    setTouched(new Set())
  }

  const current = draft.key === client.id ? draft : pristine

  const onDraftChange = (patch: Partial<ClientSettingsDraft>) => {
    if ('backchannelLogoutUri' in patch) setServerBackchannelError(undefined)
    setDraft((d) => ({ ...d, ...patch }))
    setTouched((prev) => {
      const next = new Set(prev)
      for (const key of Object.keys(patch) as (keyof ClientSettingsDraft)[]) {
        next.add(key)
      }
      return next
    })
  }

  const parsed = updateClientSchema.safeParse(current)
  const errors: ClientSettingsTabProps['errors'] = parsed.success
    ? {}
    : {
        clientId: parsed.error.issues.find((i) => i.path[0] === 'clientId')?.message,
        name: parsed.error.issues.find((i) => i.path[0] === 'name')?.message,
        backchannelLogoutUri: parsed.error.issues.find((i) => i.path[0] === 'backchannelLogoutUri')
          ?.message,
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
          client_id: current.clientId,
          name: current.name,
          enabled: current.enabled,
          direct_access_grants_enabled: current.directAccessGrants,
          oauth_device_code_grant_enabled: current.deviceCodeGrant,
          token_exchange_enabled: current.tokenExchange,
          require_pkce: current.requirePkce,
          require_pushed_authorization_requests: current.requirePushedAuthorizationRequests,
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
          ...(client.protocol === 'openid-connect' && {
            backchannel_logout_uri: current.backchannelLogoutUri.trim() || null,
            backchannel_logout_session_required: current.backchannelLogoutSessionRequired,
          }),
        },
        path: { client_id: client.id, realm_name: realm },
      },
      {
        onSuccess: () => {
          setServerBackchannelError(undefined)
          setTouched(new Set())
        },
        onError: (error) => {
          const fieldError = validationErrorsFrom(error).find(
            (e) => e.field === 'backchannel_logout_uri'
          )
          if (fieldError) setServerBackchannelError(fieldError.message)
          else toast.error(apiErrorMessage(error))
        },
      }
    )
  }

  const handleDelete = async () => {
    const deleted = await deleteClient({ path: { client_id: client.id, realm_name: realm } })
      .then(() => true)
      .catch(() => false)

    if (deleted) navigate(CLIENTS_URL(realm))
  }

  const redirectUris = client.redirect_uris ?? []

  const handleRedirectUrisChange = async (next: string[]) => {
    const added = next.find((value) => !redirectUris.some((uri) => uri.value === value))
    const removed = redirectUris.find((uri) => !next.includes(uri.value))

    if (added !== undefined) {
      if (added.trim() === '') {
        setRedirectUriError(t('settings.access.redirect_uris.required'))
        return
      }
      setRedirectUriError(undefined)
      await createRedirectUri({
        realmName: realm,
        clientId: client.id,
        payload: { value: added },
      })
      await refetch()
      toast.success(t('settings.toast.redirect_uri_added'))
      return
    }

    if (removed) {
      await deleteRedirectUri({
        realmName: realm,
        clientId: client.id,
        redirectUriId: removed.id,
      })
      await refetch()
      toast.success(t('settings.toast.redirect_uri_deleted'))
    }
  }

  const handleWebOriginsChange = async (next: string[]) => {
    const added = next.find((value) => !webOrigins.some((origin) => origin.value === value))
    const removed = webOrigins.find((origin) => !next.includes(origin.value))

    if (added !== undefined) {
      if (!isWebOriginValue(added)) {
        setWebOriginError(
          t('settings.access.web_origins.invalid', { sentinel: DERIVED_ORIGIN_SENTINEL })
        )
        return
      }
      setWebOriginError(undefined)
      try {
        await createWebOrigin({
          realmName: realm,
          clientId: client.id,
          payload: { value: added.trim() },
        })
        toast.success(t('settings.toast.web_origin_added'))
      } catch (error) {
        toast.error(error instanceof Error ? error.message : 'Failed to create web origin')
      }
      return
    }

    if (removed) {
      try {
        await deleteWebOrigin({
          realmName: realm,
          clientId: client.id,
          webOriginId: removed.id,
        })
        toast.success(t('settings.toast.web_origin_deleted'))
      } catch (error) {
        toast.error(error instanceof Error ? error.message : 'Failed to delete web origin')
      }
    }
  }

  const handlePostLogoutRedirectUrisChange = async (next: string[]) => {
    const added = next.find((value) => !postLogoutUris.some((uri) => uri.value === value))
    const removed = postLogoutUris.find((uri) => !next.includes(uri.value))

    if (added !== undefined) {
      if (added.trim() === '') {
        setPostLogoutRedirectUriError(t('settings.logout.post_logout_redirect_uris.required'))
        return
      }
      setPostLogoutRedirectUriError(undefined)
      try {
        await createPostLogoutUri({
          realmName: realm,
          clientId: client.id,
          payload: { value: added },
        })
        toast.success(t('settings.toast.post_logout_uri_added'))
      } catch {
        toast.error(t('settings.toast.post_logout_uri_create_failed'))
      }
      return
    }

    if (removed) {
      try {
        await deletePostLogoutUri({
          realmName: realm,
          clientId: client.id,
          redirectUriId: removed.id,
        })
        toast.success(t('settings.toast.post_logout_uri_deleted'))
      } catch {
        toast.error(t('settings.toast.post_logout_uri_delete_failed'))
      }
    }
  }

  return (
    <ClientSettingsTab
      client={client}
      draft={current}
      errors={{
        ...errors,
        backchannelLogoutUri: errors.backchannelLogoutUri ?? serverBackchannelError,
      }}
      dirtyCount={dirtyKeys.length}
      redirectUris={redirectUris.map((uri) => uri.value)}
      redirectUriError={redirectUriError}
      webOrigins={webOrigins.map((origin) => origin.value)}
      webOriginError={webOriginError}
      postLogoutRedirectUris={postLogoutUris.map((uri) => uri.value)}
      postLogoutRedirectUriError={postLogoutRedirectUriError}
      onDraftChange={onDraftChange}
      onRedirectUrisChange={(next) => void handleRedirectUrisChange(next)}
      onWebOriginsChange={(next) => void handleWebOriginsChange(next)}
      onPostLogoutRedirectUrisChange={(next) => void handlePostLogoutRedirectUrisChange(next)}
      onDiscard={() => {
        setDraft(pristine)
        setTouched(new Set())
      }}
      onSave={save}
      onDelete={() => void handleDelete()}
    />
  )
}
