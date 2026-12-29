import { zodResolver } from '@hookform/resolvers/zod'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { useForm } from 'react-hook-form'
import { useTranslation } from 'react-i18next'
import { useLocation, useNavigate } from 'react-router'
import { z } from 'zod'
import { AuthenticationStatus } from '@/api/api.interface.ts'
import { useAuthenticateMutation, useIdentifyMutation } from '@/api/auth.api'
import { apiErrorMessage, apiErrorReason } from '@/lib/api-error'
import { translate } from '@/lib/i18n'
import { AUTH_NAMESPACE } from '../constants'
import { followServerRedirect } from '@/lib/follow-server-redirect'
import { withAuthFlow } from '@/lib/auth-flow-query'
import { resolveLoginStep, type LoginStep } from '../utils/login-flow'
import { readLoginHint } from '../utils/login-hint'

const MAINTENANCE_REASON = 'client_under_maintenance'

const SESSION_ERROR_REASONS = new Set([
  'unauthorized',
  'session_expired',
  'session_not_found',
  'session_revoked',
  'session_create_error',
  'session_delete_error',
  'invalid_session',
  'expired_token',
])

export const authenticateSchema = z.object({
  username: z
    .string()
    .min(1, { error: () => translate(`${AUTH_NAMESPACE}:validation.username_required`) }),
  password: z
    .string()
    .min(1, { error: () => translate(`${AUTH_NAMESPACE}:validation.password_required`) }),
  remember_me: z.boolean(),
})

const identifyStepSchema = z.object({
  username: z
    .string()
    .min(1, { error: () => translate(`${AUTH_NAMESPACE}:validation.username_required`) }),
  password: z.string(),
  remember_me: z.boolean(),
})

export type AuthenticateSchema = z.infer<typeof authenticateSchema>

type Options = {
  realm_name: string | undefined
  loginError: string | null
  passwordLoginEnabled?: boolean
  getAuthParamsFromUrl: () => { clientId: string; redirectUri: string }
}

export function useLoginForm({
  realm_name,
  loginError,
  passwordLoginEnabled = true,
  getAuthParamsFromUrl,
}: Options) {
  const navigate = useNavigate()
  const { search } = useLocation()
  const { t } = useTranslation(AUTH_NAMESPACE)

  const [identifiedUsername, setIdentifiedUsername] = useState<string | null>(null)
  const loginStep: LoginStep = resolveLoginStep(
    passwordLoginEnabled,
    identifiedUsername !== null
  )

  const {
    mutate: authenticate,
    data: authenticateData,
    status: authenticateStatus,
    error: authenticateError,
    reset: resetAuthenticate,
  } = useAuthenticateMutation()

  const {
    mutate: identify,
    status: identifyStatus,
    error: identifyError,
    reset: resetIdentify,
  } = useIdentifyMutation()

  const resolver = useMemo(
    () => zodResolver(loginStep === 'identifier' ? identifyStepSchema : authenticateSchema),
    [loginStep]
  )

  const form = useForm<AuthenticateSchema>({
    resolver,
    defaultValues: { username: readLoginHint(search), password: '', remember_me: false },
  })

  useEffect(() => {
    if (!authenticateData) return
    if (authenticateData.url) {
      followServerRedirect(authenticateData.url)
    }

    if (
      authenticateData.status === AuthenticationStatus.RequiresActions &&
      authenticateData.required_actions &&
      authenticateData.required_actions.length > 0
    ) {
      const firstRequiredAction = authenticateData.required_actions[0]

      navigate(
        `/realms/${realm_name}/authentication/required-action?execution=${firstRequiredAction.toUpperCase()}`
      )
    }

    if (authenticateData.status === AuthenticationStatus.RequiresOtpChallenge) {
      // The sign-in query is kept so cancelling the challenge returns to the application's sign-in.
      navigate(withAuthFlow(`/realms/${realm_name}/authentication/otp`, search), {
        state: { email: authenticateData.email ?? null },
      })
    }
  }, [authenticateData, navigate, realm_name, search])

  const onSubmit = useCallback(
    (data: AuthenticateSchema) => {
      const realm = realm_name ?? 'master'

      if (loginStep === 'identifier') {
        const username = data.username.trim()
        resetAuthenticate()
        identify(
          { realm, data: { username } },
          {
            onSuccess: () => {
              form.setValue('username', username)
              form.setValue('password', '')
              setIdentifiedUsername(username)
              resetIdentify()
            },
          }
        )
        return
      }

      const { clientId } = getAuthParamsFromUrl()
      authenticate({
        data,
        realm,
        clientId,
      })
    },
    [
      authenticate,
      form,
      getAuthParamsFromUrl,
      identify,
      loginStep,
      realm_name,
      resetAuthenticate,
      resetIdentify,
    ]
  )

  const onBackToIdentifier = useCallback(() => {
    setIdentifiedUsername(null)
    form.setValue('password', '')
    form.clearErrors()
    resetAuthenticate()
    resetIdentify()
  }, [form, resetAuthenticate, resetIdentify])

  const activeError =
    authenticateStatus === 'error'
      ? authenticateError
      : identifyStatus === 'error'
        ? identifyError
        : null

  const authErrorStatus = (activeError as { status?: number } | null)?.status
  const authErrorReason = apiErrorReason(activeError)

  const authErrorMessage = activeError
    ? apiErrorMessage(activeError, t('login.failed'))
    : null

  const errorMessage = loginError ?? authErrorMessage

  const isSessionError = Boolean(
    (authErrorReason && SESSION_ERROR_REASONS.has(authErrorReason)) || authErrorStatus === 500
  )

  const isMaintenanceError = authErrorReason === MAINTENANCE_REASON

  return {
    form,
    loginStep,
    identifiedUsername,
    isIdentifying: identifyStatus === 'pending',
    isAuthenticating: authenticateStatus === 'pending',
    onSubmit,
    onBackToIdentifier,
    errorMessage,
    isSessionError,
    isMaintenanceError,
    resetAuthenticate,
  }
}
