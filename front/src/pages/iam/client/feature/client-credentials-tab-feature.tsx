import { useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import {
  useGetClientSecret,
  useRevokePreviousClientSecret,
  useRotateClientSecret,
  useUpdateClient,
} from '@/api/client.api'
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

type Client = Schemas.Client

export interface ClientCredentialsTabFeatureProps {
  client: Client
  realm: string
}

interface Draft extends ClientAuthenticationDraft {
  key: string
}

const pristineWithKey = (client: Client): Draft => ({
  key: authenticationKey(client),
  ...pristineDraft(client),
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

  const issue = authenticationIssue(current, confidential)
  const authError = issue ? t(ISSUE_MESSAGES[issue]) : undefined

  const dirty = (confidential && authenticationDirty(current, pristine)) || bindingDirty(current, pristine)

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

  return (
    <ClientCredentialsTab
      client={client}
      revealed={revealed}
      secret={settled ? (data?.client_secret ?? null) : null}
      isFetching={isFetching}
      forbidden={forbidden}
      failed={failed}
      previousSecret={previousSecret}
      rotating={rotating}
      revoking={revoking}
      onToggleReveal={toggleReveal}
      onRotate={(gracePeriodSecs) => {
        const changesAtSubmit = visibilityChanges.current
        rotateSecret(
          { path, body: { grace_period_secs: gracePeriodSecs } },
          {
            onSuccess: () => {
              if (visibilityChanges.current === changesAtSubmit) setRevealed(true)
            },
          }
        )
      }}
      onRevokePrevious={() => revokePrevious({ path })}
      showSecret={
        Boolean(client.secret) &&
        (client.public_client || usesSecret(client.token_endpoint_auth_method))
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
