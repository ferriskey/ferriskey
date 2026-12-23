import { useParams } from 'react-router'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { useIdentityProviderCount } from '@/api/identity-providers.api'
import { useGetRealm, useUpdateRealmSettings } from '@/api/realm.api'
import { useGetSmtpConfig } from '@/api/smtp.api'
import { useGetUsers } from '@/api/user.api'
import type { RouterParams } from '@/routes/router'
import type { Schemas } from '@/api/api.client'
import { useDraft } from '@/pages/iam/realm/feature/use-draft'
import PageSignInMethods, {
  type SignInDraft,
  type SignInErrors,
} from '../ui/page-sign-in-methods'

type LoginAlias = Schemas.LoginAlias
import { apiErrorMessage } from '@/lib/api-error'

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
  passwordLoginEnabled: true,
  passwordLoginExemptRoleId: null,
  lockoutThreshold: 0,
  lockoutDuration: 0,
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
        passwordLoginEnabled: settings.password_login_enabled,
        passwordLoginExemptRoleId: settings.password_login_exempt_role_id ?? null,
        lockoutThreshold: settings.lockout_threshold,
        lockoutDuration: settings.lockout_duration_seconds,
      }
    : DEFAULT_DRAFT

  const draft = useDraft(settings ? `${settings.id}:${settings.updated_at}` : '', pristine)
  const value = draft.value

  const {
    count: enabledIdpCount,
    isLoading: enabledIdpLoading,
    isError: enabledIdpError,
  } = useIdentityProviderCount({
    realm,
    filter: { enabled: true },
  })
  const hasEnabledIdentityProvider =
    enabledIdpLoading || enabledIdpError || enabledIdpCount > 0

  const exemptRoleId = value.passwordLoginExemptRoleId
  const {
    data: exemptRoleUsers,
    isLoading: exemptRoleUsersLoading,
    isError: exemptRoleUsersError,
  } = useGetUsers({
    realm,
    query: { role_id: exemptRoleId ?? undefined, limit: 1 },
    enabled: Boolean(exemptRoleId),
  })
  const exemptRoleHasNoUsers = Boolean(
    exemptRoleId &&
      !exemptRoleUsersLoading &&
      !exemptRoleUsersError &&
      exemptRoleUsers !== undefined &&
      exemptRoleUsers.metadata.total === 0
  )

  const errors: SignInErrors = {}
  if (value.loginAliases.length === 0) {
    errors.loginAliases = t('authentication.sign_in.validation.aliases_required')
  }
  if (value.magicLink && (!Number.isFinite(value.magicLinkTtl) || value.magicLinkTtl < 1)) {
    errors.magicLinkTtl = t('authentication.sign_in.validation.magic_link_ttl')
  }
  if (!Number.isFinite(value.lockoutThreshold) || value.lockoutThreshold < 0) {
    errors.lockoutThreshold = t('authentication.sign_in.validation.not_negative')
  }
  if (!Number.isFinite(value.lockoutDuration) || value.lockoutDuration < 0) {
    errors.lockoutDuration = t('authentication.sign_in.validation.not_negative')
  }
  if (value.lockoutThreshold > 0 && value.lockoutDuration === 0) {
    errors.lockoutDuration = t('authentication.sign_in.validation.lockout_without_duration')
  }

  const changed = (Object.keys(pristine) as (keyof SignInDraft)[]).filter((key) =>
    key === 'loginAliases'
      ? value.loginAliases.join() !== pristine.loginAliases.join()
      : value[key] !== pristine[key]
  )

  const canSave = Object.keys(errors).length === 0

  const save = () => {
    if (!canSave || changed.length === 0 || isPending) return

    updateSettings(
      {
        path: { name: realm },
        body: {
          login_aliases: value.loginAliases,
          passkey_enabled: value.passkey,
          magic_link_enabled: value.magicLink,
          magic_link_ttl: value.magicLinkTtl,
          require_mfa: value.requireMfa,
          user_registration_enabled: value.userRegistration,
          email_verification_enabled: value.emailVerification,
          forgot_password_enabled: value.forgotPassword,
          remember_me_enabled: value.rememberMe,
          account_chooser_enabled: value.accountChooser,
          account_chooser_show_email: value.accountChooserShowEmail,
          ...(value.passwordLoginEnabled !== pristine.passwordLoginEnabled
            ? { password_login_enabled: value.passwordLoginEnabled }
            : {}),
          ...(value.passwordLoginExemptRoleId !== pristine.passwordLoginExemptRoleId
            ? { password_login_exempt_role_id: value.passwordLoginExemptRoleId }
            : {}),
          lockout_threshold: value.lockoutThreshold,
          lockout_duration_seconds: value.lockoutDuration,
        },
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
      hasEnabledIdentityProvider={hasEnabledIdentityProvider}
      exemptRoleHasNoUsers={exemptRoleHasNoUsers}
      dirtyCount={changed.length}
      canSave={canSave}
      isSaving={isPending}
      onChange={draft.patch}
      onDiscard={draft.reset}
      onSave={save}
    />
  )
}
