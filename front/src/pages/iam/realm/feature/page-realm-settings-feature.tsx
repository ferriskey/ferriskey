import { useMemo } from 'react'
import { useNavigate, useParams } from 'react-router'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import {
  useDeleteRealm,
  useGetLoginSettings,
  useGetRealm,
  useGetRealmPasswordPolicy,
  useUpdateRealm,
  useUpdateRealmPasswordPolicy,
  useUpdateRealmSettings,
} from '@/api/realm.api'
import { useGetClients } from '@/api/client.api'
import { useIdentityProviderCount } from '@/api/identity-providers.api'
import { useGetResourceOwners, useUpdateResourceOwners } from '@/api/resource-owners.api'
import { useGetUsers } from '@/api/user.api'
import {
  useGetSigningKeys,
  useRevokeSigningKey,
  useRotateSigningKey,
} from '@/api/signing-keys.api'
import {
  useCreateTrustAnchor,
  useDeleteTrustAnchor,
  useGetAdvertisedAuthentication,
  useGetTrustAnchors,
  useUpdateTrustAnchor,
} from '@/api/trust-anchors.api'
import { certificateHandling } from '@/lib/certificate-handling'
import { useUserPicker } from '@/hooks/use-user-picker'
import { useRolePicker } from '@/hooks/use-role-picker'
import {
  useAddRealmWhitelistEntry,
  useGetRealmWhitelist,
  useRemoveRealmWhitelistEntry,
} from '@/api/maintenance.api'
import type { RouterParams } from '@/routes/router'
import { useRouteTabs } from '@/components/kit'
import { SigningAlgorithm } from '@/api/core.interface'
import {
  updatePasswordPolicyValidator,
  updateRealmValidator,
} from '@/pages/iam/realm/validators'
import type { Schemas } from '@/api/api.client'
import { REALM_SETTINGS_URL } from '@/routes/router'
import PageRealmSettings from '../ui/page-realm-settings'
import type { LoginDraft } from '../ui/realm-login-tab'
import type { TokensDraft } from '../ui/realm-tokens-tab'
import type { McpDraft } from '../ui/realm-mcp-tab'
import type { PolicyDraft } from '../ui/realm-password-policy-tab'
import {
  NO_CERTIFICATE_RULES,
  certificateRulesBody,
  createTrustAnchorBody,
  updateTrustAnchorBody,
  type CertificateRulesDraft,
  type TrustAnchorDraft,
} from '../trust-anchors'
import { REALM_NAMESPACE } from '../realm-namespace'
import { invalidEntries, isValidCimdHost, isValidResource } from '../mcp-validation'
import { useDraft } from './use-draft'
import {
  ownerClientOptions,
  ownersChanged,
  ownersFromList,
  ownersToList,
} from '../resource-owners'

type LoginAlias = Schemas.LoginAlias
import { apiErrorMessage } from '@/lib/api-error'

const REALM_TABS = [
  { key: 'general', labelKey: 'settings.tabs.general' },
  { key: 'login', labelKey: 'settings.tabs.login' },
  { key: 'tokens', labelKey: 'settings.tabs.tokens' },
  { key: 'certificates', labelKey: 'settings.tabs.certificates' },
  { key: 'mcp', labelKey: 'settings.tabs.mcp' },
  { key: 'password-policy', labelKey: 'settings.tabs.password_policy' },
  { key: 'maintenance', labelKey: 'settings.tabs.maintenance' },
  { key: 'keys', labelKey: 'settings.tabs.keys' },
] as const

const MASTER_REALM_OVERVIEW_URL = '/realms/master/overview'

type WhitelistKind = 'user' | 'role'

const USER_WHITELIST: WhitelistKind = 'user'
const ROLE_WHITELIST: WhitelistKind = 'role'

const DEFAULT_LOGIN: LoginDraft = {
  userRegistration: false,
  emailVerification: false,
  forgotPassword: false,
  rememberMe: false,
  passkey: false,
  magicLink: false,
  magicLinkTtl: 15,
  accountChooser: false,
  accountChooserShowEmail: false,
  passwordLoginEnabled: true,
  passwordLoginExemptRoleId: null,
  loginAliases: ['username'],
}

const DEFAULT_TOKENS: TokensDraft = {
  accessTokenLifetime: 300,
  refreshTokenLifetime: 86400,
  idTokenLifetime: 300,
  temporaryTokenLifetime: 300,
}

const OWNER_CLIENTS_LIMIT = 100

const DEFAULT_MCP: McpDraft = {
  cimdEnabled: false,
  dcrEnabled: false,
  cimdAllowedHosts: [],
  allowedResources: [],
  owners: {},
  requirePushedAuthorizationRequests: false,
}

const DEFAULT_POLICY: PolicyDraft = {
  min_length: 8,
  require_uppercase: false,
  require_lowercase: false,
  require_number: false,
  require_special: false,
  max_age_days: 0,
  min_entropy_bits: 0,
  forbid_common: false,
  check_breached: false,
}

export default function PageRealmSettingsFeature() {
  const { realm_name } = useParams<RouterParams>()
  const navigate = useNavigate()
  const { t } = useTranslation(REALM_NAMESPACE)
  const realm = realm_name ?? 'master'

  const { data: realmData, isLoading: realmLoading } = useGetRealm({ realm })
  const {
    data: loginSettings,
    isLoading: loginSettingsLoading,
    isError: loginSettingsError,
    refetch: refetchLoginSettings,
  } = useGetLoginSettings({ realm })
  const {
    data: policyData,
    isLoading: policyLoading,
    isError: policyError,
  } = useGetRealmPasswordPolicy({ realm })

  const { data: whitelistResponse } = useGetRealmWhitelist({ realm })

  const { data: ownersData, dataUpdatedAt: ownersUpdatedAt } = useGetResourceOwners({ realm })
  const { data: ownerClientsData } = useGetClients({
    realm,
    query: { client_type: 'confidential', limit: OWNER_CLIENTS_LIMIT },
  })
  const { mutate: updateOwners } = useUpdateResourceOwners()
  const { mutate: updateRealm } = useUpdateRealm()
  const { mutate: updateSettings } = useUpdateRealmSettings()
  const { mutate: updatePolicy } = useUpdateRealmPasswordPolicy()
  const { mutate: deleteRealm } = useDeleteRealm()
  const { mutate: addWhitelistEntry } = useAddRealmWhitelistEntry()
  const { mutate: removeWhitelistEntry } = useRemoveRealmWhitelistEntry()
  const {
    data: signingKeysData,
    isLoading: signingKeysLoading,
    isError: signingKeysError,
  } = useGetSigningKeys({ realm })
  const { mutate: rotateSigningKey, isPending: rotatingSigningKey } = useRotateSigningKey()
  const { mutate: revokeSigningKey, isPending: revokingSigningKey } = useRevokeSigningKey()

  const {
    data: trustAnchorsData,
    isLoading: trustAnchorsLoading,
    isError: trustAnchorsError,
  } = useGetTrustAnchors({ realm })
  const {
    data: discovery,
    isError: discoveryFailed,
    refetch: askDiscoveryAgain,
  } = useGetAdvertisedAuthentication({ realm })
  const { mutate: createTrustAnchor, isPending: creatingTrustAnchor } = useCreateTrustAnchor()
  const { mutate: updateTrustAnchor, isPending: updatingTrustAnchor } = useUpdateTrustAnchor()
  const { mutate: deleteTrustAnchor, isPending: deletingTrustAnchor } = useDeleteTrustAnchor()

  const translatedTabs = useMemo(
    () => REALM_TABS.map((item) => ({ key: item.key, label: t(item.labelKey) })),
    [t]
  )

  const { value: tab, tabs } = useRouteTabs(REALM_SETTINGS_URL(realm), translatedTabs)

  const settings = realmData?.settings

  const pristineGeneral = { displayName: realmData?.display_name ?? '' }
  const general = useDraft(
    `${realmData?.id ?? ''}:${realmData?.updated_at ?? ''}`,
    pristineGeneral
  )

  const pristineLogin: LoginDraft = loginSettings
    ? {
        userRegistration: loginSettings.user_registration_enabled,
        emailVerification: loginSettings.email_verification_enabled,
        forgotPassword: loginSettings.forgot_password_enabled,
        rememberMe: loginSettings.remember_me_enabled,
        passkey: loginSettings.passkey_enabled,
        magicLink: loginSettings.magic_link_enabled,
        magicLinkTtl: loginSettings.magic_link_ttl,
        accountChooser: settings?.account_chooser_enabled ?? loginSettings.account_chooser_enabled,
        accountChooserShowEmail: settings?.account_chooser_show_email ?? false,
        passwordLoginEnabled:
          settings?.password_login_enabled ?? loginSettings.password_login_enabled,
        passwordLoginExemptRoleId: settings?.password_login_exempt_role_id ?? null,
        loginAliases:
          loginSettings.login_aliases.length > 0
            ? loginSettings.login_aliases
            : (['username'] as LoginAlias[]),
      }
    : {
        ...DEFAULT_LOGIN,
        accountChooser: settings?.account_chooser_enabled ?? DEFAULT_LOGIN.accountChooser,
        accountChooserShowEmail:
          settings?.account_chooser_show_email ?? DEFAULT_LOGIN.accountChooserShowEmail,
        passwordLoginEnabled:
          settings?.password_login_enabled ?? DEFAULT_LOGIN.passwordLoginEnabled,
        passwordLoginExemptRoleId:
          settings?.password_login_exempt_role_id ?? DEFAULT_LOGIN.passwordLoginExemptRoleId,
      }
  const login = useDraft(
    loginSettings
      ? `${loginSettings.name}:${settings?.updated_at ?? ''}`
      : `realm:${realmData?.id ?? ''}:${settings?.updated_at ?? ''}`,
    pristineLogin
  )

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

  const exemptRoleId = login.value.passwordLoginExemptRoleId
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

  const pristineTokens: TokensDraft = settings
    ? {
        accessTokenLifetime: settings.access_token_lifetime,
        refreshTokenLifetime: settings.refresh_token_lifetime,
        idTokenLifetime: settings.id_token_lifetime,
        temporaryTokenLifetime: settings.temporary_token_lifetime,
      }
    : DEFAULT_TOKENS
  const tokensDraft = useDraft(
    settings ? `${settings.id}:${settings.updated_at}` : '',
    pristineTokens
  )

  const pristineRules: CertificateRulesDraft = settings
    ? {
        requireCertificateAuthentication: settings.require_client_certificate_authentication,
        requireBoundAccessTokens: settings.require_certificate_bound_access_tokens,
      }
    : NO_CERTIFICATE_RULES
  const rules = useDraft(
    settings ? `${settings.id}:${settings.updated_at}` : '',
    pristineRules
  )

  const pristineMcp: McpDraft = settings
    ? {
        cimdEnabled: settings.cimd_enabled,
        dcrEnabled: settings.dcr_enabled,
        cimdAllowedHosts: settings.cimd_allowed_hosts,
        allowedResources: settings.allowed_resources,
        owners: ownersFromList(ownersData?.data ?? []),
        requirePushedAuthorizationRequests: settings.require_pushed_authorization_requests,
      }
    : DEFAULT_MCP
  const mcp = useDraft(
    settings ? `${settings.id}:${settings.updated_at}:${ownersUpdatedAt}` : '',
    pristineMcp
  )

  const pristinePolicy: PolicyDraft = policyData
    ? {
        min_length: policyData.min_length,
        require_uppercase: policyData.require_uppercase,
        require_lowercase: policyData.require_lowercase,
        require_number: policyData.require_number,
        require_special: policyData.require_special,
        max_age_days: policyData.max_age_days ?? 0,
        min_entropy_bits: policyData.min_entropy_bits,
        forbid_common: policyData.forbid_common,
        check_breached: policyData.check_breached,
      }
    : DEFAULT_POLICY
  const policy = useDraft(
    policyData ? `${policyData.id}:${policyData.updated_at}` : '',
    pristinePolicy
  )

  const whitelist = useMemo(() => whitelistResponse?.data ?? [], [whitelistResponse])

  const whitelistedUserIds = whitelist
    .filter((entry) => entry.user_id)
    .map((entry) => entry.user_id as string)
  const whitelistedRoleIds = whitelist
    .filter((entry) => entry.role_id)
    .map((entry) => entry.role_id as string)
  const userPicker = useUserPicker({ realm, selectedIds: whitelistedUserIds })
  const rolePicker = useRolePicker({ realm, selectedIds: whitelistedRoleIds })

  const entryIdFor = (kind: WhitelistKind, id: string) =>
    whitelist.find((entry) => (kind === USER_WHITELIST ? entry.user_id : entry.role_id) === id)
      ?.id

  const generalParsed = updateRealmValidator.safeParse({
    name: realmData?.name ?? '',
    display_name: general.value.displayName,
    default_signing_algorithm: SigningAlgorithm.RS256,
  })
  const displayNameError = generalParsed.success
    ? undefined
    : generalParsed.error.issues.find((issue) => issue.path[0] === 'display_name')?.message

  const loginAliasesError =
    login.value.loginAliases.length === 0
      ? t('login.identifiers.min_selected')
      : undefined

  const policyParsed = updatePasswordPolicyValidator.safeParse(policy.value)
  const policyErrors: Partial<Record<keyof PolicyDraft, string>> = {}
  if (!policyParsed.success) {
    for (const issue of policyParsed.error.issues) {
      const field = issue.path[0] as keyof PolicyDraft
      if (!policyErrors[field]) policyErrors[field] = issue.message
    }
  }

  const mcpValid =
    invalidEntries(mcp.value.cimdAllowedHosts, isValidCimdHost).length === 0 &&
    invalidEntries(mcp.value.allowedResources, isValidResource).length === 0

  const generalDirty = general.value.displayName !== pristineGeneral.displayName
  const loginDirty =
    Boolean(loginSettings) &&
    (login.value.userRegistration !== pristineLogin.userRegistration ||
      login.value.emailVerification !== pristineLogin.emailVerification ||
      login.value.forgotPassword !== pristineLogin.forgotPassword ||
      login.value.rememberMe !== pristineLogin.rememberMe ||
      login.value.passkey !== pristineLogin.passkey ||
      login.value.magicLink !== pristineLogin.magicLink ||
      login.value.magicLinkTtl !== pristineLogin.magicLinkTtl ||
      login.value.accountChooser !== pristineLogin.accountChooser ||
      login.value.accountChooserShowEmail !== pristineLogin.accountChooserShowEmail ||
      login.value.passwordLoginEnabled !== pristineLogin.passwordLoginEnabled ||
      login.value.passwordLoginExemptRoleId !== pristineLogin.passwordLoginExemptRoleId ||
      login.value.loginAliases.join() !== pristineLogin.loginAliases.join())
  const tokensDirty =
    tokensDraft.value.accessTokenLifetime !== pristineTokens.accessTokenLifetime ||
    tokensDraft.value.refreshTokenLifetime !== pristineTokens.refreshTokenLifetime ||
    tokensDraft.value.idTokenLifetime !== pristineTokens.idTokenLifetime ||
    tokensDraft.value.temporaryTokenLifetime !== pristineTokens.temporaryTokenLifetime
  const rulesDirty =
    rules.value.requireCertificateAuthentication !== pristineRules.requireCertificateAuthentication ||
    rules.value.requireBoundAccessTokens !== pristineRules.requireBoundAccessTokens
  const mcpSettingsDirty =
    mcp.value.cimdEnabled !== pristineMcp.cimdEnabled ||
    mcp.value.dcrEnabled !== pristineMcp.dcrEnabled ||
    mcp.value.cimdAllowedHosts.join() !== pristineMcp.cimdAllowedHosts.join() ||
    mcp.value.allowedResources.join() !== pristineMcp.allowedResources.join() ||
    mcp.value.requirePushedAuthorizationRequests !==
      pristineMcp.requirePushedAuthorizationRequests
  const mcpOwnersDirty = ownersChanged(
    pristineMcp.owners,
    mcp.value.owners,
    mcp.value.allowedResources
  )
  const mcpDirty = mcpSettingsDirty || mcpOwnersDirty
  const policyDirty = (
    Object.keys(pristinePolicy) as (keyof PolicyDraft)[]
  ).some((key) => policy.value[key] !== pristinePolicy[key])

  const dirtyCount =
    (generalDirty ? 1 : 0) +
    (loginDirty ? 1 : 0) +
    (tokensDirty ? 1 : 0) +
    (rulesDirty ? 1 : 0) +
    (mcpDirty ? 1 : 0) +
    (policyDirty ? 1 : 0)

  const canSave = !displayNameError && !loginAliasesError && mcpValid && policyParsed.success

  const discard = () => {
    general.reset()
    login.reset()
    tokensDraft.reset()
    rules.reset()
    mcp.reset()
    policy.reset()
  }

  const save = () => {
    if (!realm_name || !canSave) return

    if (generalDirty && realmData) {
      const displayName = general.value.displayName.trim()
      updateRealm(
        {
          path: { name: realm_name },
          body: { name: realmData.name, display_name: displayName ? displayName : null },
        },
        { onSuccess: () => toast.success(t('settings.toast.updated')) }
      )
    }

    const saveOwners = () =>
      updateOwners(
        {
          realm: realm_name,
          owners: ownersToList(mcp.value.owners, mcp.value.allowedResources),
        },
        {
          onError: (error: Error) =>
            toast.error(apiErrorMessage(error, t('settings.toast.owners_failed'))),
        }
      )

    if (!loginDirty && !tokensDirty && !rulesDirty && !mcpSettingsDirty && mcpOwnersDirty) saveOwners()

    if (loginDirty || tokensDirty || rulesDirty || mcpSettingsDirty) {
      updateSettings({
        path: { name: realm_name },
        body: {
          ...(loginDirty
            ? {
                user_registration_enabled: login.value.userRegistration,
                email_verification_enabled: login.value.emailVerification,
                forgot_password_enabled: login.value.forgotPassword,
                remember_me_enabled: login.value.rememberMe,
                passkey_enabled: login.value.passkey,
                magic_link_enabled: login.value.magicLink,
                magic_link_ttl: login.value.magicLinkTtl,
                account_chooser_enabled: login.value.accountChooser,
                account_chooser_show_email: login.value.accountChooserShowEmail,
                ...(login.value.passwordLoginEnabled !== pristineLogin.passwordLoginEnabled
                  ? { password_login_enabled: login.value.passwordLoginEnabled }
                  : {}),
                ...(login.value.passwordLoginExemptRoleId !==
                pristineLogin.passwordLoginExemptRoleId
                  ? { password_login_exempt_role_id: login.value.passwordLoginExemptRoleId }
                  : {}),
                login_aliases: login.value.loginAliases,
              }
            : {}),
          ...(tokensDirty
            ? {
                access_token_lifetime: tokensDraft.value.accessTokenLifetime,
                refresh_token_lifetime: tokensDraft.value.refreshTokenLifetime,
                id_token_lifetime: tokensDraft.value.idTokenLifetime,
                temporary_token_lifetime: tokensDraft.value.temporaryTokenLifetime,
              }
            : {}),
          ...certificateRulesBody(rules.value, pristineRules),
          ...(mcpSettingsDirty
            ? {
                cimd_enabled: mcp.value.cimdEnabled,
                dcr_enabled: mcp.value.dcrEnabled,
                cimd_allowed_hosts: mcp.value.cimdAllowedHosts,
                allowed_resources: mcp.value.allowedResources,
                require_pushed_authorization_requests:
                  mcp.value.requirePushedAuthorizationRequests,
              }
            : {}),
        },
      }, {
        onSuccess: () => {
          if (mcpOwnersDirty) saveOwners()
        },
        onError: (error: Error) =>
          toast.error(apiErrorMessage(error, t('settings.toast.settings_failed'))),
      })
    }

    if (policyDirty) {
      updatePolicy(
        { path: { realm_name }, body: policy.value },
        {
          onSuccess: () => toast.success(t('settings.toast.policy_updated')),
          onError: (error: Error) =>
            toast.error(apiErrorMessage(error, t('settings.toast.policy_failed'))),
        }
      )
    }
  }

  const handleDeleteRealm = () => {
    if (!realm_name) return

    deleteRealm(
      { path: { name: realm_name } },
      {
        onSuccess: () => {
          toast.success(t('settings.toast.deleted', { name: realm_name }))
          navigate(MASTER_REALM_OVERVIEW_URL)
        },
      }
    )
  }

  const syncWhitelist = (kind: WhitelistKind, current: string[], next: string[]) => {
    for (const id of next) {
      if (current.includes(id)) continue
      addWhitelistEntry({
        body: kind === USER_WHITELIST ? { user_id: id } : { role_id: id },
        path: { realm_name: realm },
      })
    }

    for (const id of current) {
      if (next.includes(id)) continue
      const entryId = entryIdFor(kind, id)
      if (entryId) removeWhitelistEntry({ path: { realm_name: realm, entry_id: entryId } })
    }
  }

  const handleRotateKey = () => {
    rotateSigningKey(
      { realm },
      {
        onSuccess: () => toast.success(t('settings.toast.key_rotated')),
        onError: (error: Error) =>
          toast.error(apiErrorMessage(error, t('settings.toast.key_rotate_failed'))),
      }
    )
  }

  const handleRevokeKey = (kid: string) => {
    revokeSigningKey(
      { realm, kid },
      {
        onSuccess: () => toast.success(t('settings.toast.key_revoked')),
        onError: (error: Error) =>
          toast.error(apiErrorMessage(error, t('settings.toast.key_revoke_failed'))),
      }
    )
  }

  const handleCreateAnchor = (draft: TrustAnchorDraft, onSaved: () => void) => {
    createTrustAnchor(
      { realm, body: createTrustAnchorBody(draft) },
      {
        onSuccess: () => {
          toast.success(t('settings.toast.anchor_created'))
          onSaved()
        },
        onError: (error: Error) =>
          toast.error(apiErrorMessage(error, t('settings.toast.anchor_create_failed'))),
      }
    )
  }

  const handleUpdateAnchor = (id: string, draft: TrustAnchorDraft, onSaved: () => void) => {
    updateTrustAnchor(
      { realm, id, body: updateTrustAnchorBody(draft) },
      {
        onSuccess: () => {
          toast.success(t('settings.toast.anchor_updated'))
          onSaved()
        },
        onError: (error: Error) =>
          toast.error(apiErrorMessage(error, t('settings.toast.anchor_update_failed'))),
      }
    )
  }

  const handleDeleteAnchor = (id: string) => {
    deleteTrustAnchor(
      { realm, id },
      {
        onSuccess: () => toast.success(t('settings.toast.anchor_deleted')),
        onError: (error: Error) =>
          toast.error(apiErrorMessage(error, t('settings.toast.anchor_delete_failed'))),
      }
    )
  }

  return (
    <PageRealmSettings
      realm={realmData}
      isLoading={realmLoading}
      tab={tab}
      tabs={tabs}
      displayName={general.value.displayName}
      displayNameError={displayNameError}
      signingAlgorithm={settings?.default_signing_algorithm ?? SigningAlgorithm.RS256}
      isMaster={realm_name === 'master'}
      login={login.value}
      loginLoading={loginSettingsLoading}
      loginFailed={loginSettingsError || !loginSettings}
      onRetryLoginSettings={() => void refetchLoginSettings()}
      loginAliasesError={loginAliasesError}
      hasEnabledIdentityProvider={hasEnabledIdentityProvider}
      exemptRoleHasNoUsers={exemptRoleHasNoUsers}
      tokensValue={tokensDraft.value}
      mcp={mcp.value}
      mcpOwnerClients={ownerClientOptions(ownerClientsData?.data ?? [])}
      policy={policy.value}
      policyErrors={policyErrors}
      policyLoading={policyLoading}
      policyFailed={policyError || !policyData}
      maintenanceUsers={userPicker.items}
      onSearchMaintenanceUsers={userPicker.onSearchChange}
      isSearchingMaintenanceUsers={userPicker.loading}
      maintenanceRoles={rolePicker.items}
      onSearchMaintenanceRoles={rolePicker.onSearchChange}
      isSearchingMaintenanceRoles={rolePicker.loading}
      whitelistedUserIds={whitelistedUserIds}
      whitelistedRoleIds={whitelistedRoleIds}
      signingKeys={{
        keys: signingKeysData?.data ?? [],
        isLoading: signingKeysLoading,
        isError: signingKeysError,
        isRotating: rotatingSigningKey,
        isRevoking: revokingSigningKey,
        onRotate: handleRotateKey,
        onRevoke: handleRevokeKey,
      }}
      certificates={{
        certificateHandling: certificateHandling(discovery, discoveryFailed),
        onRetryCertificateHandling: () => void askDiscoveryAgain(),
        rules: rules.value,
        anchors: {
          items: trustAnchorsData?.data ?? [],
          isLoading: trustAnchorsLoading,
          isError: trustAnchorsError,
          isSaving: creatingTrustAnchor || updatingTrustAnchor,
          isDeleting: deletingTrustAnchor,
          onCreate: handleCreateAnchor,
          onUpdate: handleUpdateAnchor,
          onDelete: handleDeleteAnchor,
        },
        onRulesChange: rules.patch,
      }}
      dirtyCount={dirtyCount}
      canSave={canSave}
      onDisplayNameChange={(v) => general.patch({ displayName: v })}
      onLoginChange={login.patch}
      onTokensChange={tokensDraft.patch}
      onMcpChange={mcp.patch}
      onPolicyChange={policy.patch}
      onWhitelistedUsersChange={(next) =>
        syncWhitelist(USER_WHITELIST, whitelistedUserIds, next)
      }
      onWhitelistedRolesChange={(next) =>
        syncWhitelist(ROLE_WHITELIST, whitelistedRoleIds, next)
      }
      onDeleteRealm={handleDeleteRealm}
      onDiscard={discard}
      onSave={save}
    />
  )
}
