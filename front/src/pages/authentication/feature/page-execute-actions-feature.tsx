import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useForm } from 'react-hook-form'
import { zodResolver } from '@hookform/resolvers/zod'
import { useTranslation } from 'react-i18next'
import { useLocation, useParams } from 'react-router'
import { toast } from 'sonner'
import type { Schemas } from '@/api/api.client'
import { DEFAULT_PASSWORD_POLICY, usePublicPasswordPolicy } from '@/api/password-policy.api'
import {
  useExecuteActionSetupOtp,
  useExecuteActionUpdatePassword,
  useExecuteActionVerifyOtp,
  useExecuteActionWebauthnCreate,
  useExecuteActionWebauthnCreateOptions,
  useStartExecuteActions,
} from '@/api/trident.api'
import {
  apiErrorMessage,
  apiErrorPayload,
  partitionFieldErrors,
  validationErrorsFrom,
  type ApiRequestError,
} from '@/lib/api-error'
import { followServerRedirect } from '@/lib/follow-server-redirect'
import { isWebAuthnAvailable, startRegistration } from '@/lib/webauthn'
import { AUTH_NAMESPACE, DEFAULT_AUTHENTICATOR_LABEL } from '../constants'
import { POST_LOGIN_RETURN_KEY } from './page-device-verify-feature'
import {
  buildUpdatePasswordSchema,
  type UpdatePasswordSchema,
} from '../schemas/update-password.schema'
import { verifyOtpSchema, type VerifyOtpSchema } from '../schemas/verify-otp.schema'
import PageExecuteActions, { type ExecuteActionsPhase } from '../ui/page-execute-actions'

type RequiredAction = Schemas.RequiredAction

const FIELD_BY_API_FIELD: Record<string, keyof UpdatePasswordSchema> = {
  password: 'password',
  new_password: 'password',
  value: 'password',
}

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value)

const EXPIRED_LINK_STATUSES = new Set([400, 401, 404, 410])

const isExpiredOrInvalidLinkError = (error: unknown): boolean => {
  const status =
    (error as ApiRequestError | null | undefined)?.status ?? apiErrorPayload(error)?.status
  return typeof status === 'number' && EXPIRED_LINK_STATUSES.has(status)
}

export default function PageExecuteActionsFeature() {
  const { realm_name } = useParams()
  const realm = realm_name ?? 'master'
  const { t } = useTranslation(AUTH_NAMESPACE)
  const location = useLocation()

  const searchParams = useMemo(() => new URLSearchParams(location.search), [location.search])
  const tokenId = searchParams.get('token_id')
  const token = searchParams.get('token')

  const [phase, setPhase] = useState<ExecuteActionsPhase>('loading')
  const [currentAction, setCurrentAction] = useState<RequiredAction | null>(null)
  const [completedActions, setCompletedActions] = useState<RequiredAction[]>([])
  const [remainingActions, setRemainingActions] = useState<RequiredAction[]>([])
  const [errorMessage, setErrorMessage] = useState<string | null>(null)
  const [isPasskeyLoading, setIsPasskeyLoading] = useState(false)

  const initializedRef = useRef(false)

  const { mutateAsync: startExecuteActions } = useStartExecuteActions()
  const { mutateAsync: submitPassword, isPending: isPasswordPending } =
    useExecuteActionUpdatePassword()
  const { mutateAsync: submitOtp, isPending: isOtpPending } = useExecuteActionVerifyOtp()
  const { mutateAsync: fetchWebauthnOptions } = useExecuteActionWebauthnCreateOptions()
  const { mutateAsync: submitWebauthnCredential } = useExecuteActionWebauthnCreate()

  const { data: policyData } = usePublicPasswordPolicy(realm)
  const resolvedPolicy = policyData ?? DEFAULT_PASSWORD_POLICY
  const passwordSchema = useMemo(
    () => buildUpdatePasswordSchema(resolvedPolicy),
    [resolvedPolicy]
  )

  const passwordForm = useForm<UpdatePasswordSchema>({
    resolver: zodResolver(passwordSchema),
    defaultValues: { password: '', confirmPassword: '' },
  })

  const otpForm = useForm<VerifyOtpSchema>({
    resolver: zodResolver(verifyOtpSchema),
    defaultValues: { pin: '', deviceName: '' },
  })

  const {
    data: otpSetupData,
    isError: otpSetupError,
    refetch: refetchOtpSetup,
  } = useExecuteActionSetupOtp({
    realm,
    enabled: phase === 'active' && currentAction === 'configure_otp',
  })

  useEffect(() => {
    if (otpSetupError) {
      toast.error(t('configure_otp.setup_failed'))
    }
  }, [otpSetupError, t])

  const applyProgress = useCallback(
    (response: Schemas.ExecuteActionsResponse) => {
      setErrorMessage(null)
      setCompletedActions(response.completed_actions ?? [])
      setRemainingActions(response.remaining_actions ?? [])

      if (response.status === 'completed') {
        setCurrentAction(null)
        setPhase('completing')
        if (response.redirect_url) {
          try {
            const target = new URL(response.redirect_url, window.location.origin)
            const accountPath = `/realms/${realm}/account`
            if (
              target.origin === window.location.origin &&
              (target.pathname === accountPath || target.pathname.startsWith(`${accountPath}/`))
            ) {
              sessionStorage.setItem(
                POST_LOGIN_RETURN_KEY,
                `${target.pathname}${target.search}${target.hash}`
              )
            }
          } catch {
            // sessionStorage disabled or invalid URL — fall back to normal redirect
          }
          followServerRedirect(response.redirect_url)
        }
        return
      }

      setCurrentAction(response.current_action ?? null)
      setPhase(response.current_action ? 'active' : 'expired')
    },
    [realm]
  )

  const runBootstrap = useCallback(async () => {
    setErrorMessage(null)
    setPhase('loading')
    try {
      if (tokenId && token) {
        const response = await startExecuteActions({
          path: { realm_name: realm },
          body: { token_id: tokenId, token },
        })
        // Strip single-use query params so a page refresh resumes via the
        // HttpOnly execution cookie instead of re-redeeming the consumed link.
        window.history.replaceState(null, '', location.pathname)
        applyProgress(response)
      } else {
        const response = await window.tanstackApi.client.get(
          '/realms/{realm_name}/login-actions/execute-actions/status',
          {
            path: { realm_name: realm },
          }
        )
        applyProgress(response)
      }
    } catch (error) {
      if (isExpiredOrInvalidLinkError(error)) {
        setErrorMessage(null)
        setPhase('expired')
      } else {
        setErrorMessage(apiErrorMessage(error, t('execute_actions.error.description')))
        setPhase('error')
      }
    }
  }, [applyProgress, location.pathname, realm, startExecuteActions, t, token, tokenId])

  useEffect(() => {
    if (initializedRef.current) return
    initializedRef.current = true
    void runBootstrap()
  }, [runBootstrap])

  const onSubmitPassword = passwordForm.handleSubmit(async (payload) => {
    setErrorMessage(null)
    try {
      const response = await submitPassword({
        path: { realm_name: realm },
        body: { value: payload.password },
      })
      passwordForm.reset()
      applyProgress(response)
    } catch (error) {
      const fieldErrors = validationErrorsFrom(error)
      const { byField, unattached } = partitionFieldErrors(
        fieldErrors,
        (field) => FIELD_BY_API_FIELD[field]
      )
      for (const [field, message] of byField) {
        passwordForm.setError(field, { type: 'server', message })
      }
      if (fieldErrors.length === 0 || unattached.length > 0) {
        setErrorMessage(
          unattached.join(' — ') || apiErrorMessage(error, t('update_password.failed'))
        )
      }
    }
  })

  const onSubmitOtp = useCallback(
    async (values: VerifyOtpSchema) => {
      setErrorMessage(null)
      try {
        const response = await submitOtp({
          path: { realm_name: realm },
          body: {
            code: values.pin,
            label: values.deviceName.trim() || DEFAULT_AUTHENTICATOR_LABEL,
          },
        })
        otpForm.reset()
        applyProgress(response)
      } catch (error) {
        setErrorMessage(apiErrorMessage(error, t('execute_actions.otp_failed')))
      }
    },
    [applyProgress, otpForm, realm, submitOtp, t]
  )

  const onRegisterPasskey = useCallback(async () => {
    if (!isWebAuthnAvailable()) {
      toast.error(t('passkey.unsupported'))
      return
    }

    setErrorMessage(null)
    setIsPasskeyLoading(true)
    try {
      const optionsRes = await fetchWebauthnOptions({
        path: { realm_name: realm },
      })

      const publicKey = optionsRes.publicKey
      if (!isRecord(publicKey)) {
        throw new Error('Missing publicKey in passkey creation options')
      }

      const credential = await startRegistration(publicKey)
      const response = await submitWebauthnCredential({
        path: { realm_name: realm },
        body: credential,
      })

      toast.success(t('configure_passkey.success'))
      applyProgress(response)
    } catch (error) {
      if (
        error instanceof DOMException &&
        (error.name === 'NotAllowedError' || error.name === 'InvalidStateError')
      ) {
        toast.info(t('configure_passkey.already_exists'))
      } else {
        setErrorMessage(apiErrorMessage(error, t('configure_passkey.failed')))
      }
    } finally {
      setIsPasskeyLoading(false)
    }
  }, [applyProgress, fetchWebauthnOptions, realm, submitWebauthnCredential, t])

  return (
    <PageExecuteActions
      realmName={realm}
      phase={phase}
      currentAction={currentAction}
      completedActions={completedActions}
      remainingActions={remainingActions}
      errorMessage={errorMessage}
      passwordForm={passwordForm}
      passwordPolicy={resolvedPolicy}
      onSubmitPassword={onSubmitPassword}
      isPasswordPending={isPasswordPending}
      otpForm={otpForm}
      otpSecret={otpSetupData?.secret}
      otpQrCodeUrl={otpSetupData?.otpauth_url}
      otpSetupError={otpSetupError}
      onRetryOtpSetup={() => {
        void refetchOtpSetup({ cancelRefetch: false })
      }}
      onSubmitOtp={onSubmitOtp}
      isOtpPending={isOtpPending}
      onRegisterPasskey={onRegisterPasskey}
      isPasskeyLoading={isPasskeyLoading}
      onRetry={() => {
        void runBootstrap()
      }}
    />
  )
}
