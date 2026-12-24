import { useParams } from 'react-router'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { useGetRealm, useUpdateRealmSettings } from '@/api/realm.api'
import { useGetSmtpConfig } from '@/api/smtp.api'
import type { RouterParams } from '@/routes/router'
import type { Schemas } from '@/api/api.client'
import { useDraft } from '@/pages/iam/realm/feature/use-draft'
import PageSignInMethods, {
  type SignInDraft,
  type SignInErrors,
} from '../ui/page-sign-in-methods'

type LoginAlias = Schemas.LoginAlias
import { apiErrorMessage } from '@/lib/api-error'

const MAX_I32 = 2_147_483_647
const MIN_LOCKOUT_THRESHOLD = 1
const MAX_LOCKOUT_THRESHOLD = 100

const DEFAULT_DRAFT: SignInDraft = {
  loginAliases: ['username'],
  passkey: false,
  magicLink: false,
  magicLinkTtl: 15,
  requireMfa: false,
  userRegistration: false,
  emailVerification: false,
  forgotPassword: false,
  rememberMe: false,
  accountChooser: false,
  accountChooserShowEmail: false,
  lockoutThreshold: 5,
  lockoutDuration: 0,
  lockoutWaitIncrement: 0,
  lockoutMaxWait: null,
  failureWindow: null,
  permanentLockoutAfter: 0,
  lockWindow: null,
}

export default function PageSignInMethodsFeature() {
  const { t } = useTranslation('console')
  const { realm_name } = useParams<RouterParams>()
  const realm = realm_name ?? 'master'

  const { data: realmData, isLoading } = useGetRealm({ realm })
  const { data: smtpConfig, isError: smtpFailed } = useGetSmtpConfig({ realm })
  const { mutate: updateSettings, isPending } = useUpdateRealmSettings()

  const settings = realmData?.settings

  const pristine: SignInDraft = settings
    ? {
        loginAliases:
          settings.login_aliases.length > 0
            ? settings.login_aliases
            : (['username'] as LoginAlias[]),
        passkey: settings.passkey_enabled,
        magicLink: settings.magic_link_enabled,
        magicLinkTtl: settings.magic_link_ttl,
        requireMfa: settings.require_mfa,
        userRegistration: settings.user_registration_enabled,
        emailVerification: settings.email_verification_enabled,
        forgotPassword: settings.forgot_password_enabled,
        rememberMe: settings.remember_me_enabled,
        accountChooser: settings.account_chooser_enabled,
        accountChooserShowEmail: settings.account_chooser_show_email,
        lockoutThreshold: settings.lockout_threshold,
        lockoutDuration: settings.lockout_duration_seconds,
        lockoutWaitIncrement: settings.lockout_wait_increment_seconds,
        lockoutMaxWait: settings.lockout_max_wait_seconds ?? null,
        failureWindow: settings.failure_window_seconds ?? null,
        permanentLockoutAfter: settings.permanent_lockout_after,
        lockWindow: settings.lock_window_seconds ?? null,
      }
    : DEFAULT_DRAFT

  const draft = useDraft(settings ? `${settings.id}:${settings.updated_at}` : '', pristine)
  const value = draft.value

  const errors: SignInErrors = {}
  if (value.loginAliases.length === 0) {
    errors.loginAliases = t('authentication.sign_in.validation.aliases_required')
  }
  if (value.magicLink && (!Number.isFinite(value.magicLinkTtl) || value.magicLinkTtl < 1)) {
    errors.magicLinkTtl = t('authentication.sign_in.validation.magic_link_ttl')
  }
  if (
    !Number.isInteger(value.lockoutThreshold) ||
    value.lockoutThreshold < MIN_LOCKOUT_THRESHOLD ||
    value.lockoutThreshold > MAX_LOCKOUT_THRESHOLD
  ) {
    errors.lockoutThreshold = t('authentication.sign_in.validation.threshold_range')
  }
  if (!Number.isInteger(value.lockoutDuration) || value.lockoutDuration < 0) {
    errors.lockoutDuration = t('authentication.sign_in.validation.not_negative')
  } else if (value.lockoutDuration > MAX_I32) {
    errors.lockoutDuration = t('authentication.sign_in.validation.exceeds_maximum')
  }
  if (!Number.isInteger(value.lockoutWaitIncrement) || value.lockoutWaitIncrement < 0) {
    errors.lockoutWaitIncrement = t('authentication.sign_in.validation.not_negative')
  } else if (value.lockoutWaitIncrement > MAX_I32) {
    errors.lockoutWaitIncrement = t('authentication.sign_in.validation.exceeds_maximum')
  }
  if (value.lockoutMaxWait !== null) {
    if (!Number.isInteger(value.lockoutMaxWait) || value.lockoutMaxWait < 1) {
      errors.lockoutMaxWait = t('authentication.sign_in.validation.positive_seconds')
    } else if (value.lockoutMaxWait > MAX_I32) {
      errors.lockoutMaxWait = t('authentication.sign_in.validation.exceeds_maximum')
    } else if (value.lockoutMaxWait < value.lockoutDuration) {
      errors.lockoutMaxWait = t('authentication.sign_in.validation.max_wait_below_duration')
    }
  }
  if (value.failureWindow !== null) {
    if (!Number.isInteger(value.failureWindow) || value.failureWindow < 1) {
      errors.failureWindow = t('authentication.sign_in.validation.positive_seconds')
    } else if (value.failureWindow > MAX_I32) {
      errors.failureWindow = t('authentication.sign_in.validation.exceeds_maximum')
    }
  }
  if (!Number.isInteger(value.permanentLockoutAfter) || value.permanentLockoutAfter < 0) {
    errors.permanentLockoutAfter = t('authentication.sign_in.validation.not_negative')
  } else if (value.permanentLockoutAfter > MAX_I32) {
    errors.permanentLockoutAfter = t('authentication.sign_in.validation.exceeds_maximum')
  }
  if (value.lockWindow !== null) {
    if (!Number.isInteger(value.lockWindow) || value.lockWindow < 1) {
      errors.lockWindow = t('authentication.sign_in.validation.positive_seconds')
    } else if (value.lockWindow > MAX_I32) {
      errors.lockWindow = t('authentication.sign_in.validation.exceeds_maximum')
    }
  }

  const changed = (Object.keys(pristine) as (keyof SignInDraft)[]).filter((key) =>
    key === 'loginAliases'
      ? value.loginAliases.join() !== pristine.loginAliases.join()
      : value[key] !== pristine[key]
  )

  const canSave = Object.keys(errors).length === 0

  const save = () => {
    if (!canSave || changed.length === 0 || isPending) return

    const body: Schemas.UpdateRealmSettingValidator = {}
    if (value.loginAliases.join() !== pristine.loginAliases.join()) {
      body.login_aliases = value.loginAliases
    }
    if (value.passkey !== pristine.passkey) body.passkey_enabled = value.passkey
    if (value.magicLink !== pristine.magicLink) body.magic_link_enabled = value.magicLink
    if (value.magicLinkTtl !== pristine.magicLinkTtl) body.magic_link_ttl = value.magicLinkTtl
    if (value.requireMfa !== pristine.requireMfa) body.require_mfa = value.requireMfa
    if (value.userRegistration !== pristine.userRegistration) {
      body.user_registration_enabled = value.userRegistration
    }
    if (value.emailVerification !== pristine.emailVerification) {
      body.email_verification_enabled = value.emailVerification
    }
    if (value.forgotPassword !== pristine.forgotPassword) {
      body.forgot_password_enabled = value.forgotPassword
    }
    if (value.rememberMe !== pristine.rememberMe) body.remember_me_enabled = value.rememberMe
    if (value.accountChooser !== pristine.accountChooser) {
      body.account_chooser_enabled = value.accountChooser
    }
    if (value.accountChooserShowEmail !== pristine.accountChooserShowEmail) {
      body.account_chooser_show_email = value.accountChooserShowEmail
    }
    if (value.lockoutThreshold !== pristine.lockoutThreshold) {
      body.lockout_threshold = value.lockoutThreshold
    }
    if (value.lockoutDuration !== pristine.lockoutDuration) {
      body.lockout_duration_seconds = value.lockoutDuration
    }
    if (value.lockoutWaitIncrement !== pristine.lockoutWaitIncrement) {
      body.lockout_wait_increment_seconds = value.lockoutWaitIncrement
    }
    if (value.lockoutMaxWait !== pristine.lockoutMaxWait) {
      body.lockout_max_wait_seconds = value.lockoutMaxWait
    }
    if (value.failureWindow !== pristine.failureWindow) {
      body.failure_window_seconds = value.failureWindow
    }
    if (value.permanentLockoutAfter !== pristine.permanentLockoutAfter) {
      body.permanent_lockout_after = value.permanentLockoutAfter
    }
    if (value.lockWindow !== pristine.lockWindow) {
      body.lock_window_seconds = value.lockWindow
    }

    updateSettings(
      {
        path: { name: realm },
        body,
      },
      {
        onSuccess: () => toast.success(t('authentication.sign_in.toast.updated')),
        onError: (error: Error) =>
          toast.error(apiErrorMessage(error, t('authentication.sign_in.toast.update_failed'))),
      }
    )
  }

  return (
    <PageSignInMethods
      value={value}
      errors={errors}
      isLoading={isLoading}
      notFound={!isLoading && !settings}
      smtpConfigured={Boolean(smtpConfig) && !smtpFailed}
      dirtyCount={changed.length}
      canSave={canSave}
      isSaving={isPending}
      onChange={draft.patch}
      onDiscard={draft.reset}
      onSave={save}
    />
  )
}
