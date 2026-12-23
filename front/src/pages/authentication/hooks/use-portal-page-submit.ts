import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useLocation, useNavigate } from 'react-router'
import { toast } from 'sonner'
import { AuthenticationStatus } from '@/api/api.interface'
import {
  SESSION_EXPIRED_REASON,
  useAuthenticateMutation,
  useRegistrationMutation,
  useResendVerificationEmailMutation,
} from '@/api/auth.api'
import { apiErrorMessage, apiErrorReason, validationErrorsFrom } from '@/lib/api-error'
import { useForgotPassword, useResetPassword } from '@/api/password-reset.api'
import { useChallengeOtp, useSendMagicLink, useSetupOtp, useVerifyOtp } from '@/api/trident.api'
import { useDeviceVerify } from '@/api/device.api'
import { useSubmitConsent } from '@/api/consent.api'
import type { Schemas } from '@/api/api.client'
import { useAuth } from '@/hooks/use-auth'
import {
  approvedScopesForDeny,
  approvedScopesFromFormData,
  type ConsentScopeView,
} from '../utils/consent-decision'
import { useOAuthParams } from './use-oauth-params'
import { POST_LOGIN_RETURN_KEY } from '../feature/page-device-verify-feature'
import {
  AUTH_NAMESPACE,
  DEFAULT_AUTHENTICATOR_LABEL,
  DEVICE_ACTION,
  type DeviceAction,
} from '../constants'
import { followServerRedirect } from '@/lib/follow-server-redirect'
import { continueLogin } from '../utils/continue-login'
import { withAuthFlow } from '@/lib/auth-flow-query'

export type DeviceVerifyResult = 'approved' | 'denied' | null

/**
 * The magic link is verified by the route, above the portal wrapper. A custom
 * `magic_link_verify` page gets the route's state through this, and its submit
 * button runs the verification again.
 */
export interface MagicLinkVerifyOptions {
  isVerifying: boolean
  errorMessage: string | null
  onVerify: () => void
}

type PortalPageSubmit = {
  onSubmit?: (data: FormData) => void
  /**
   * `true` while the current page's submit network call is in flight.
   * The wrapper uses this to flip the `submit_button` block into its
   * loader/disabled state — so the user gets a visible "click did
   * something" hint instead of staring at a frozen form.
   */
  isSubmitting: boolean
  /**
   * Device-verify only: the deny action. Fired by the wrapper when a
   * `device_deny_button` (`data-fk-action="device-deny"`) is clicked —
   * reads the typed `user_code` from the form and POSTs with action=deny.
   */
  onDeviceDeny?: (data: FormData) => void
  /**
   * Device-verify only: `'approved'` / `'denied'` once the backend has
   * recorded the decision. The wrapper swaps the custom tree for the
   * hardcoded result screen when this is set; `null` while the form is
   * still being filled in.
   */
  deviceResult?: DeviceVerifyResult
  /** Device-verify only: clears the result so the user can verify another code. */
  onDeviceReset?: () => void
  onConsentDeny?: (data: FormData) => void
}

/**
 * Returns an `onSubmit(FormData)` handler tailored to the portal page type.
 * The wrapper passes this to the renderer when the realm admin has built a
 * custom page tree; the renderer wraps the tree in a <form> and the submit
 * block triggers this handler with the inputs' name-keyed values.
 *
 * `onFormError` is invoked whenever a submit fails with a user-meaningful
 * message — the wrapper hoists this into a `form_error_banner` block so
 * the page can show the error inline (mirrors what the React default
 * theme does with a red banner above the form). When the handler omits
 * the callback or the user fixes the field, callers can pass `null` to
 * clear the banner.
 */
export function usePortalPageSubmit(
  pageType: Schemas.PortalPageType,
  options?: {
    onFormError?: (message: string | null) => void
    consentOptionalScopes?: ConsentScopeView[]
    magicLinkVerify?: MagicLinkVerifyOptions
  },
): PortalPageSubmit {
  const onFormError = options?.onFormError
  const magicLinkVerify = options?.magicLinkVerify
  const optionalScopesOption = options?.consentOptionalScopes
  const consentOptionalScopes = useMemo(
    () => optionalScopesOption ?? [],
    [optionalScopesOption],
  )
  const { t } = useTranslation(AUTH_NAMESPACE)
  const { realm_name, getAuthParamsFromUrl } = useOAuthParams()
  const navigate = useNavigate()
  const { search } = useLocation()
  const {
    mutate: authenticate,
    data: authenticateData,
    isPending: isAuthenticating,
  } = useAuthenticateMutation()

  // Mirror the post-success navigation from useLoginForm so the custom-tree
  // login flow ends up at the same callback / required-action / OTP screens.
  useEffect(() => {
    if (pageType !== 'login' || !authenticateData) return
    if (authenticateData.url) {
      followServerRedirect(authenticateData.url)
      return
    }
    if (
      authenticateData.status === AuthenticationStatus.RequiresActions &&
      authenticateData.required_actions &&
      authenticateData.required_actions.length > 0
    ) {
      const first = authenticateData.required_actions[0]
      navigate(
        `/realms/${realm_name}/authentication/required-action?execution=${first.toUpperCase()}`,
      )
      return
    }
    if (authenticateData.status === AuthenticationStatus.RequiresOtpChallenge) {
      // The sign-in query is kept so cancelling the challenge returns to the application's sign-in.
      navigate(withAuthFlow(`/realms/${realm_name}/authentication/otp`, search), {
        state: { email: authenticateData.email ?? null },
      })
    }
  }, [pageType, authenticateData, navigate, realm_name, search])

  const loginSubmit = useCallback(
    (data: FormData) => {
      // Map the conventional block names back to the API's payload. An
      // `email_input` defaults to name="email" but the auth endpoint expects
      // `username`, so accept either field name.
      const username = String(data.get('email') ?? data.get('username') ?? '').trim()
      const password = String(data.get('password') ?? '')
      if (!username || !password) {
        const msg = t('form.login_fields_required')
        onFormError?.(msg)
        return
      }
      // Clear any stale error from a previous attempt before firing the
      // new one — keeps the banner from showing a misleading message
      // while the network call is in flight.
      onFormError?.(null)
      const { clientId } = getAuthParamsFromUrl()
      authenticate(
        {
          data: { username, password },
          realm: realm_name ?? 'master',
          clientId,
        },
        {
          // Surface the API error so the page can render its
          // `form_error_banner` block inline (mirrors the React default
          // theme's red banner). An expired login session is already
          // toasted with a Reload action by the mutation — we don't
          // double up.
          onError: (error: Error) => {
            if (apiErrorReason(error) === SESSION_EXPIRED_REASON) return
            onFormError?.(apiErrorMessage(error, t('form.login_failed')))
          },
        },
      )
    },
    [authenticate, getAuthParamsFromUrl, onFormError, realm_name, t],
  )

  // Magic-link request: the customised page collects an email and hands it
  // straight to the same `send-magic-link` endpoint the hardcoded
  // `PageMagicLinkRequestFeature` uses. We don't navigate on success —
  // staying on the same page lets the admin's tree render its own "we sent
  // it" state if they've authored one; a toast keeps the user informed
  // either way as a safety net.
  const { mutate: sendMagicLink, isPending: isSendingMagicLink } = useSendMagicLink()
  const magicLinkSubmit = useCallback(
    (data: FormData) => {
      const email = String(data.get('email') ?? data.get('username') ?? '').trim()
      if (!email) return
      sendMagicLink(
        {
          path: { realm_name: realm_name ?? 'master' },
          body: { email },
        },
        {
          onSuccess: () => toast.success(t('magic_link.toast.sent')),
          onError: () => toast.error(t('magic_link.toast.send_failed')),
        },
      )
    },
    [realm_name, sendMagicLink, t],
  )

  // Register: mirrors the React `PageRegisterFeature` payload — email,
  // password, optional first/last name and username. Confirm-password (if
  // the admin includes it) is checked client-side before the POST; an empty
  // confirm field passes (treated as "no confirmation requested").
  const {
    mutate: registration,
    data: registrationData,
    isPending: isRegistering,
  } = useRegistrationMutation()
  const { setAuthTokens } = useAuth()
  useEffect(() => {
    if (pageType !== 'register' || !registrationData) return
    if (registrationData.status === 'redirect') {
      followServerRedirect(registrationData.data.url)
      return
    }
    if (registrationData.status === 'authenticated') {
      setAuthTokens(
        registrationData.data.access_token,
        registrationData.data.refresh_token ?? null,
        registrationData.data.id_token ?? null,
      )
      navigate(`/realms/${realm_name}/overview`, { replace: true })
      return
    }
    // Backend returned a "verify your email" state — go to the confirmation
    // screen. The email is carried via location state purely for display.
    // The sign-in query is kept so "Back to login" there returns to the application.
    navigate(withAuthFlow(`/realms/${realm_name}/authentication/check-your-email`, search), {
      replace: true,
    })
  }, [pageType, registrationData, setAuthTokens, navigate, realm_name, search])

  const registerSubmit = useCallback(
    (data: FormData) => {
      const email = String(data.get('email') ?? '').trim()
      const password = String(data.get('password') ?? '')
      const passwordConfirm = String(data.get('password_confirm') ?? '')
      if (passwordConfirm && passwordConfirm !== password) {
        onFormError?.(t('form.passwords_mismatch'))
        return
      }
      if (!email || !password) {
        onFormError?.(t('form.register_fields_required'))
        return
      }
      onFormError?.(null)
      registration(
        {
          path: { realm_name: realm_name ?? 'master' },
          body: {
            email,
            password,
            username: String(data.get('username') ?? '').trim() || undefined,
            first_name: String(data.get('first_name') ?? '').trim() || null,
            last_name: String(data.get('last_name') ?? '').trim() || null,
          },
        },
        {
          onError: (error: Error) =>
            onFormError?.(apiErrorMessage(error, t('form.register_failed'))),
        },
      )
    },
    [onFormError, realm_name, registration, t],
  )

  // Verify-email: the only meaningful action from the user is "send me
  // another verification email".
  const { mutate: resendVerification, isPending: isResendingVerification } =
    useResendVerificationEmailMutation()

  // Forgot password: collect the email, POST to the realm's
  // `/login-actions/forgot-password`. The endpoint always returns 200
  // (anti-enumeration), and `useForgotPassword` already toasts both
  // success and failure — we only need to surface client-side empty-email
  // feedback via the form-error banner.
  const { mutate: forgotPassword, isPending: isForgotPasswordPending } =
    useForgotPassword()
  const forgotPasswordSubmit = useCallback(
    (data: FormData) => {
      const email = String(data.get('email') ?? '').trim()
      if (!email) {
        onFormError?.(t('form.forgot_email_required'))
        return
      }
      onFormError?.(null)
      forgotPassword({
        path: { realm_name: realm_name ?? 'master' },
        body: { email },
      })
    },
    [forgotPassword, onFormError, realm_name, t],
  )

  // Reset password: the token is the `token_id` in the URL (set by the
  // backend's email link). Reads new password + confirm from the form,
  // verifies match, then POSTs the reset.
  const { mutate: resetPassword, isPending: isResetPasswordPending } =
    useResetPassword()
  const resetPasswordSubmit = useCallback(
    (data: FormData) => {
      const password = String(data.get('password') ?? '')
      const passwordConfirm = String(data.get('password_confirm') ?? '')
      if (!password) {
        onFormError?.(t('form.reset_password_required'))
        return
      }
      if (passwordConfirm && passwordConfirm !== password) {
        onFormError?.(t('form.passwords_mismatch'))
        return
      }
      const params = new URLSearchParams(window.location.search)
      const tokenId = params.get('token_id') ?? params.get('token') ?? ''
      const token = params.get('token') ?? ''
      if (!tokenId) {
        onFormError?.(t('form.reset_link_missing'))
        return
      }
      onFormError?.(null)
      resetPassword(
        {
          path: { realm_name: realm_name ?? 'master' },
          body: { token_id: tokenId, token, new_password: password },
        },
        {
          // The backend signs the user back in on a successful reset and
          // returns the OAuth callback URL (`login_url` — `code` + `state`)
          // — same shape as a normal login. Following it lets the app
          // exchange the code for tokens and land on the post-login
          // destination, which matches the React fallback's behaviour.
          // If for any reason `login_url` is missing, fall back to the
          // login page with a success toast so the user can re-sign-in
          // manually with their new password.
          onSuccess: (response) => {
            const loginUrl = (response as { login_url?: string | null } | undefined)
              ?.login_url
            if (loginUrl) {
              followServerRedirect(loginUrl)
              return
            }
            toast.success(t('form.reset_succeeded'))
            navigate(`/realms/${realm_name ?? 'master'}/authentication/login`)
          },
          onError: (error: Error) =>
            onFormError?.(apiErrorMessage(error, t('form.reset_failed'))),
        },
      )
    },
    [navigate, onFormError, realm_name, resetPassword, t],
  )
  const verifyEmailSubmit = useCallback(
    () => {
      resendVerification(
        { realm: realm_name ?? 'master' },
        {
          onSuccess: () => toast.success(t('form.verification_sent')),
          onError: (error) =>
            toast.error(apiErrorMessage(error, t('verify_email.resend_failed'))),
        },
      )
    },
    [realm_name, resendVerification, t],
  )

  // Device verify (RFC 8628): approve is the form submit, deny is the
  // `data-fk-action="device-deny"` button routed back here by the wrapper.
  // Both read the typed `user_code` (the segmented input holds 8 flat chars,
  // so we re-insert the dash to match the stored XXXX-XXXX code) and POST to
  // the verify endpoint. A 401 means "not signed in yet" — stash the return
  // URL and bounce to login, exactly like the hardcoded device feature.
  const { mutateAsync: verifyDevice, isPending: isVerifyingDevice } = useDeviceVerify()
  const [deviceResult, setDeviceResult] = useState<DeviceVerifyResult>(null)
  const deviceRedirectingToLogin = useRef(false)
  const runDeviceVerify = useCallback(
    async (data: FormData, action: DeviceAction) => {
      const raw = String(data.get('user_code') ?? '')
        .trim()
        .toUpperCase()
        .replace('-', '')
      if (raw.length !== 8) {
        onFormError?.(t('form.device_code_required'))
        return
      }
      const userCode = `${raw.slice(0, 4)}-${raw.slice(4)}`
      onFormError?.(null)
      try {
        const response = await verifyDevice({
          realm: realm_name ?? 'master',
          data: { user_code: userCode, action },
        })
        setDeviceResult(response.status === 'denied' ? 'denied' : 'approved')
      } catch (err) {
        const error = err as { status?: number; data?: { redirect_uri?: string } }
        if (error.status === 401) {
          if (deviceRedirectingToLogin.current) return
          deviceRedirectingToLogin.current = true
          try {
            sessionStorage.setItem(
              POST_LOGIN_RETURN_KEY,
              error.data?.redirect_uri ??
                `${window.location.pathname}${window.location.search}`,
            )
          } catch {
            // sessionStorage disabled — the user lands on /overview after
            // login instead of back here. Acceptable degradation.
          }
          navigate(`/realms/${realm_name ?? 'master'}/authentication/login`, {
            replace: true,
          })
          return
        }
        onFormError?.(apiErrorMessage(err, t('device.failed')))
      }
    },
    [navigate, onFormError, realm_name, verifyDevice, t],
  )
  const deviceApproveSubmit = useCallback(
    (data: FormData) => {
      void runDeviceVerify(data, DEVICE_ACTION.APPROVE)
    },
    [runDeviceVerify],
  )
  const deviceDenySubmit = useCallback(
    (data: FormData) => {
      void runDeviceVerify(data, DEVICE_ACTION.DENY)
    },
    [runDeviceVerify],
  )
  const deviceReset = useCallback(() => {
    deviceRedirectingToLogin.current = false
    setDeviceResult(null)
    onFormError?.(null)
  }, [onFormError])

  // TOTP setup: submit reads the 6-digit code + optional device label from
  // the form, pulls the `secret` from the cached `useSetupOtp` query
  // (already prefetched by `PortalLayoutWrapper`), and posts to verify.
  // On success the response itself says what comes next (a redirect url or
  // further required actions), same as the React `ConfigureOtpFeature`.
  //
  // All hooks for this branch run unconditionally (rules-of-hooks); the
  // query just sits idle when we're not on the totp_setup page.
  //
  // Called for its effect, not its data: this is what makes the server issue and
  // persist the pending enrolment that `verify-otp` later reads back. The secret it
  // returns is rendered by the portal renderer, and is no longer sent back on submit.
  useSetupOtp({
    realm: realm_name ?? 'master',
    enabled: pageType === 'totp_setup',
  })
  const {
    mutate: verifyOtp,
    data: verifyOtpData,
    status: verifyOtpStatus,
    isPending: isVerifyingOtp,
  } = useVerifyOtp()
  // After a successful verify, hand control back to the auth flow so the
  // next required action (or final redirect) runs.
  useEffect(() => {
    if (pageType !== 'totp_setup') return
    if (verifyOtpData && verifyOtpStatus === 'success') {
      continueLogin(verifyOtpData, navigate, realm_name)
    }
  }, [pageType, verifyOtpData, verifyOtpStatus, navigate, realm_name])

  const totpSetupSubmit = useCallback(
    (data: FormData) => {
      const code = String(data.get('totp') ?? '').trim()
      const label = String(data.get('device_name') ?? '').trim() || DEFAULT_AUTHENTICATOR_LABEL
      if (!code) {
        toast.error(t('form.otp_code_required'))
        return
      }
      // The secret is no longer sent: the server reads back the enrolment it issued
      // itself, so a client-supplied secret is neither needed nor accepted (FK-003).
      verifyOtp(
        {
          data: { code, label },
          realm: realm_name,
        },
        {
          onError: () => toast.error(t('form.otp_code_mismatch')),
        },
      )
    },
    [realm_name, verifyOtp, t],
  )

  // OTP challenge: the second step of a sign-in. Same call and same continuation as the React
  // `PageOtpChallengeFeature`, which a custom `totp` tree replaces.
  const { mutate: challengeOtp, isPending: isChallengingOtp } = useChallengeOtp()
  const totpChallengeSubmit = useCallback(
    (data: FormData) => {
      const code = String(data.get('totp') ?? '').trim()
      if (!code) {
        onFormError?.(t('form.otp_code_required'))
        return
      }
      onFormError?.(null)
      challengeOtp(
        { data: { code }, realm: realm_name },
        {
          onSuccess: (response) => continueLogin(response, navigate, realm_name),
          onError: (error) => {
            const message =
              apiErrorReason(error) === 'bad_request' && validationErrorsFrom(error).length === 0
                ? t('otp.invalid')
                : apiErrorMessage(error, t('otp.invalid'))
            onFormError?.(message)
          },
        },
      )
    },
    [challengeOtp, navigate, onFormError, realm_name, t],
  )

  const magicLinkVerifySubmit = magicLinkVerify?.onVerify

  const { mutate: submitConsentDecision, isPending: isSubmittingConsentDecision } =
    useSubmitConsent()
  const runConsentSubmit = useCallback(
    (approvedScopes: string[]) => {
      const consentToken =
        new URLSearchParams(window.location.search).get('consent_token') ?? ''
      if (!consentToken) {
        onFormError?.(t('form.consent_token_missing'))
        return
      }
      onFormError?.(null)
      submitConsentDecision(
        {
          path: { realm_name: realm_name ?? 'master' },
          body: { consent_token: consentToken, approved_scopes: approvedScopes },
        },
        {
          onSuccess: (response) => {
            followServerRedirect(response.redirect_url)
          },
          onError: (error) =>
            onFormError?.(apiErrorMessage(error, t('form.consent_failed'))),
        },
      )
    },
    [onFormError, realm_name, submitConsentDecision, t],
  )
  const consentAllowSubmit = useCallback(
    (data: FormData) => {
      runConsentSubmit(approvedScopesFromFormData(consentOptionalScopes, data))
    },
    [consentOptionalScopes, runConsentSubmit],
  )
  const consentDenySubmit = useCallback(() => {
    runConsentSubmit(approvedScopesForDeny())
  }, [runConsentSubmit])

  // All hooks above run unconditionally so the order stays stable across
  // renders. We only branch on `pageType` *here*, at the return level, to
  // pick which submit handler the wrapper exposes for this page. The
  // `isSubmitting` flag aggregates the in-flight mutations that matter for
  // *this* page, so the `submit_button` block knows when to show its
  // loader without leaking unrelated busy states (e.g. a magic-link send
  // doesn't affect the totp-setup page's submit button).
  //
  // The switch is exhaustive on purpose: a new page type does not compile
  // until someone decides what its submit button does. A page whose button
  // has no handler looks fine and does nothing when clicked.
  switch (pageType) {
    case 'login':
      return { onSubmit: loginSubmit, isSubmitting: isAuthenticating }
    case 'magic_link_request':
      return { onSubmit: magicLinkSubmit, isSubmitting: isSendingMagicLink }
    case 'magic_link_verify':
      return {
        onSubmit: magicLinkVerifySubmit,
        isSubmitting: magicLinkVerify?.isVerifying ?? false,
      }
    case 'register':
      return { onSubmit: registerSubmit, isSubmitting: isRegistering }
    case 'verify_email':
      return { onSubmit: verifyEmailSubmit, isSubmitting: isResendingVerification }
    case 'totp':
      return { onSubmit: totpChallengeSubmit, isSubmitting: isChallengingOtp }
    case 'totp_setup':
      return { onSubmit: totpSetupSubmit, isSubmitting: isVerifyingOtp }
    case 'forgot_password':
      return { onSubmit: forgotPasswordSubmit, isSubmitting: isForgotPasswordPending }
    case 'reset_password':
      return { onSubmit: resetPasswordSubmit, isSubmitting: isResetPasswordPending }
    case 'device_verify':
      return {
        onSubmit: deviceApproveSubmit,
        onDeviceDeny: deviceDenySubmit,
        deviceResult,
        onDeviceReset: deviceReset,
        isSubmitting: isVerifyingDevice,
      }
    case 'consent':
      return {
        onSubmit: consentAllowSubmit,
        onConsentDeny: consentDenySubmit,
        isSubmitting: isSubmittingConsentDecision,
      }
    // No form to submit: these pages only inform, or act through their own buttons.
    case 'email_verified':
    case 'device_verified':
    case 'account_chooser':
      return { isSubmitting: false }
    default: {
      const unhandled: never = pageType
      return unhandled
    }
  }
}
