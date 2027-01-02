import { useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import {
  useGetClientSecret,
  useRevokePreviousClientSecret,
  useRotateClientSecret,
  useUpdateClient,
} from '@/api/client.api'
import { useGetRealm } from '@/api/realm.api'
import type { Schemas } from '@/api/api.client'
import { apiErrorMessage } from '@/lib/api-error'
import ClientCredentialsTab from '../ui/client-credentials-tab'
import { useGetAdvertisedAuthentication } from '@/api/trust-anchors.api'
import { certificateHandling } from '@/lib/certificate-handling'
import {
  authenticationDirty,
  authenticationIssue,
  authenticationKey,
  bindingDirty,
  isConsoleClient,
  pristineDraft,
  updateBody,
  usesSecret,
  type AuthenticationIssue,
  type ClientAuthenticationDraft,
} from '../client-authentication'
import {
  pristineSecretLifetime,
  rotateRequestBody,
  secretLifetimeDirty,
  secretLifetimeIssue,
  secretLifetimeValue,
  type RotateGraceChoice,
  type SecretLifetimeDraft,
} from '../client-secret-lifetime'

type Client = Schemas.Client

export interface ClientCredentialsTabFeatureProps {
  client: Client
  realm: string
}

interface Draft extends ClientAuthenticationDraft {
  key: string
}

interface LifetimeState extends SecretLifetimeDraft {
  key: string
}

const pristineWithKey = (client: Client): Draft => ({
  key: authenticationKey(client),
  ...pristineDraft(client),
})

const lifetimeKey = (client: Client) =>
  JSON.stringify([client.id, client.secret_lifetime_secs ?? null])

const pristineLifetimeWithKey = (client: Client): LifetimeState => ({
  key: lifetimeKey(client),
  ...pristineSecretLifetime(client.secret_lifetime_secs),
})

const STALE_DRAFT = ''

const ISSUE_MESSAGES: Record<AuthenticationIssue, string> = {
  keys_uri_required: 'credentials.authentication.keys.uri_required',
  keys_invalid_json: 'credentials.authentication.keys.invalid_json',
  subject_required: 'credentials.authentication.subject.required',
}

const sameInstant = (a: string | undefined, b: string | undefined) =>
  a !== undefined && b !== undefined && Date.parse(a) === Date.parse(b)

export default function ClientCredentialsTabFeature({
  client,
  realm,
}: ClientCredentialsTabFeatureProps) {
  const { t } = useTranslation('client')
  const [revealed, setRevealed] = useState(false)
  const visibilityChanges = useRef(0)
  const toggleReveal = () => {
    visibilityChanges.current += 1
    setRevealed((r) => !r)
  }

  const { data: realmData } = useGetRealm({ realm })
  const { data, error, isFetching } = useGetClientSecret({
    realm,
    clientId: client.id,
    enabled: revealed,
  })
  const { mutate: updateClient, isPending: saving } = useUpdateClient()

  const {
    data: discovery,
    isError: discoveryFailed,
    refetch: askDiscoveryAgain,
  } = useGetAdvertisedAuthentication({ realm })
  const confidential = !client.public_client
  const pristine = pristineWithKey(client)
  const [draft, setDraft] = useState<Draft>(pristine)
  if (draft.key !== pristine.key) setDraft(pristine)
  const current = draft.key === pristine.key ? draft : pristine

  const pristineLifetime = pristineLifetimeWithKey(client)
  const [lifetimeDraft, setLifetimeDraft] = useState<LifetimeState>(pristineLifetime)
  if (lifetimeDraft.key !== pristineLifetime.key) setLifetimeDraft(pristineLifetime)
  const currentLifetime =
    lifetimeDraft.key === pristineLifetime.key ? lifetimeDraft : pristineLifetime

  const { mutate: rotateSecret, isPending: rotating } = useRotateClientSecret()
  const { mutate: revokePrevious, isPending: revoking } = useRevokePreviousClientSecret()
  const path = { realm_name: realm, client_id: client.id }

  const status = (error as { status?: number } | null)?.status
  const forbidden = revealed && status === 403
  const failed = revealed && Boolean(error) && !forbidden

  const settled = revealed && !isFetching && !error
  const revealedPrevious = data?.previous_secret
  const previousSecret =
    settled &&
    revealedPrevious &&
    sameInstant(revealedPrevious.expires_at, client.previous_secret?.expires_at)
      ? revealedPrevious.client_secret
      : null

  const secretExpiresAt =
    client.secret_expires_at !== undefined
      ? client.secret_expires_at
      : settled
        ? (data?.secret_expires_at ?? null)
        : null

  const issue = authenticationIssue(current, confidential)
  const authError = issue ? t(ISSUE_MESSAGES[issue]) : undefined

  const dirty =
    (confidential && authenticationDirty(current, pristine)) || bindingDirty(current, pristine)

  const lifetimeIssue = secretLifetimeIssue(currentLifetime)
  const lifetimeError = lifetimeIssue ? t('credentials.lifetime.custom_error') : undefined
  const lifetimeDirty = secretLifetimeDirty(currentLifetime, client.secret_lifetime_secs)

  const save = () => {
    if (authError) return

    updateClient(
      {
        body: updateBody(current, pristine, confidential),
        path: { client_id: client.id, realm_name: realm },
      },
      {
        onSuccess: () => setDraft((saved) => ({ ...saved, key: STALE_DRAFT })),
        onError: (updateError) => toast.error(apiErrorMessage(updateError)),
      }
    )
  }

  const saveLifetime = () => {
    if (lifetimeError) return

    updateClient(
      {
        body: { secret_lifetime_secs: secretLifetimeValue(currentLifetime) },
        path: { client_id: client.id, realm_name: realm },
      },
      {
        onSuccess: () => setLifetimeDraft((saved) => ({ ...saved, key: STALE_DRAFT })),
        onError: (updateError) => toast.error(apiErrorMessage(updateError)),
      }
    )
  }

  const showSecret = Boolean(client.secret)

  return (
    <ClientCredentialsTab
      client={client}
      revealed={revealed}
      secret={settled ? (data?.client_secret ?? null) : null}
      secretExpiresAt={secretExpiresAt}
      realmSecretLifetimeSecs={
        realmData ? (realmData.settings?.client_secret_lifetime_secs ?? null) : undefined
      }
      realmDefaultGraceSecs={
        realmData ? (realmData.settings?.client_secret_default_grace_secs ?? null) : undefined
      }
      isFetching={isFetching}
      forbidden={forbidden}
      failed={failed}
      previousSecret={previousSecret}
      rotating={rotating}
      revoking={revoking}
      onToggleReveal={toggleReveal}
      onRotate={(choice: RotateGraceChoice) => {
        const changesAtSubmit = visibilityChanges.current
        rotateSecret(
          { path, body: rotateRequestBody(choice) },
          {
            onSuccess: () => {
              if (visibilityChanges.current === changesAtSubmit) setRevealed(true)
            },
          }
        )
      }}
      onRevokePrevious={() => revokePrevious({ path })}
      showSecret={showSecret}
      dormantSecret={!client.public_client && !usesSecret(client.token_endpoint_auth_method)}
      secretLifetime={
        confidential && showSecret
          ? {
              draft: currentLifetime,
              error: lifetimeError,
              dirty: lifetimeDirty,
              saving,
              onChange: (patch) => setLifetimeDraft((d) => ({ ...d, ...patch })),
              onDiscard: () => setLifetimeDraft(pristineLifetime),
              onSave: saveLifetime,
            }
          : undefined
      }
      authentication={
        client.protocol !== 'openid-connect'
          ? undefined
          : {
              draft: current,
              confidential,
              storedMethod: pristine.method,
              storedBoundAccessTokens: pristine.boundAccessTokens,
              consoleClient: isConsoleClient(client),
              certificateHandling: certificateHandling(discovery, discoveryFailed),
              onRetryCertificateHandling: () => void askDiscoveryAgain(),
              error: authError,
              dirty,
              saving,
              onChange: (patch) => setDraft((d) => ({ ...d, ...patch })),
              onDiscard: () => setDraft(pristine),
              onSave: save,
            }
      }
    />
  )
}
