import { useTranslation } from 'react-i18next'
import SaveBar from '@/components/kit/save-bar'
import { Button, PageShell, PageTabs, type TabItem } from '@/components/kit'
import type { PickableEntity } from '@/components/kit'
import { cn } from '@/lib/utils'
import { tokens } from '@/styles/style-tokens'
import type { Schemas } from '@/api/api.client'
import RealmGeneralTab from './realm-general-tab'
import RealmLoginTab, { type LoginDraft } from './realm-login-tab'
import RealmTokensTab, { type TokensDraft } from './realm-tokens-tab'
import RealmMcpTab, { type McpDraft } from './realm-mcp-tab'
import type { OwnerClientOption } from '../resource-owners'
import RealmPasswordPolicyTab, { type PolicyDraft } from './realm-password-policy-tab'
import RealmMaintenanceTab from './realm-maintenance-tab'
import RealmCertificatesTab, { type RealmCertificatesTabProps } from './realm-certificates-tab'
import RealmSigningKeysTab, { type RealmSigningKeysTabProps } from './realm-signing-keys-tab'
import { REALM_NAMESPACE } from '../realm-namespace'

type Realm = Schemas.Realm

export interface PageRealmSettingsProps {
  realm?: Realm
  isLoading: boolean
  tab: string
  tabs: TabItem[]
  displayName: string
  displayNameError?: string
  signingAlgorithm: string
  isMaster: boolean
  login: LoginDraft
  loginLoading: boolean
  loginFailed: boolean
  onRetryLoginSettings: () => void
  loginAliasesError?: string
  hasEnabledIdentityProvider: boolean
  exemptRoleHasNoUsers: boolean
  tokensValue: TokensDraft
  mcp: McpDraft
  mcpOwnerClients: OwnerClientOption[]
  policy: PolicyDraft
  policyErrors: Partial<Record<keyof PolicyDraft, string>>
  policyLoading: boolean
  policyFailed: boolean
  maintenanceUsers: PickableEntity[]
  onSearchMaintenanceUsers: (search: string) => void
  isSearchingMaintenanceUsers: boolean
  maintenanceRoles: PickableEntity[]
  onSearchMaintenanceRoles: (search: string) => void
  isSearchingMaintenanceRoles: boolean
  whitelistedUserIds: string[]
  whitelistedRoleIds: string[]
  signingKeys: RealmSigningKeysTabProps
  certificates: RealmCertificatesTabProps
  dirtyCount: number
  canSave: boolean
  onDisplayNameChange: (v: string) => void
  onLoginChange: (patch: Partial<LoginDraft>) => void
  onTokensChange: (patch: Partial<TokensDraft>) => void
  onMcpChange: (patch: Partial<McpDraft>) => void
  onPolicyChange: (patch: Partial<PolicyDraft>) => void
  onWhitelistedUsersChange: (next: string[]) => void
  onWhitelistedRolesChange: (next: string[]) => void
  onDeleteRealm: () => void
  onDiscard: () => void
  onSave: () => void
}

export default function PageRealmSettings({
  realm,
  isLoading,
  tab,
  tabs,
  displayName,
  displayNameError,
  signingAlgorithm,
  isMaster,
  login,
  loginLoading,
  loginFailed,
  onRetryLoginSettings,
  loginAliasesError,
  hasEnabledIdentityProvider,
  exemptRoleHasNoUsers,
  tokensValue,
  mcp,
  mcpOwnerClients,
  policy,
  policyErrors,
  policyLoading,
  policyFailed,
  maintenanceUsers,
  onSearchMaintenanceUsers,
  isSearchingMaintenanceUsers,
  maintenanceRoles,
  onSearchMaintenanceRoles,
  isSearchingMaintenanceRoles,
  whitelistedUserIds,
  whitelistedRoleIds,
  signingKeys,
  certificates,
  dirtyCount,
  canSave,
  onDisplayNameChange,
  onLoginChange,
  onTokensChange,
  onMcpChange,
  onPolicyChange,
  onWhitelistedUsersChange,
  onWhitelistedRolesChange,
  onDeleteRealm,
  onDiscard,
  onSave,
}: PageRealmSettingsProps) {
  const { t } = useTranslation(REALM_NAMESPACE)

  if (isLoading) {
    return (
      <PageShell>
        <div className='h-5 w-48 animate-pulse rounded bg-neutral-100 dark:bg-fk-raised' />
        <div className='mt-2 h-4 w-72 animate-pulse rounded bg-neutral-100 dark:bg-fk-raised' />
        <div className='mt-6 h-40 animate-pulse rounded bg-neutral-100 dark:bg-fk-raised' />
      </PageShell>
    )
  }

  if (!realm) {
    return (
      <PageShell>
        <div className={cn(tokens.surface.panel, 'grid place-items-center px-6 py-16')}>
          <p className='text-sm font-medium text-neutral-700 dark:text-neutral-300'>
            {t('settings.not_found.title')}
          </p>
          <p className='mt-1 max-w-sm text-center text-sm text-neutral-500 dark:text-neutral-400'>
            {t('settings.not_found.description')}
          </p>
        </div>
      </PageShell>
    )
  }

  return (
    <PageShell>
      <div
        className={cn(
          'flex flex-wrap items-start justify-between gap-3',
          tokens.header.spacing
        )}
      >
        <div className='min-w-0'>
          <h1 className={tokens.header.title}>{t('settings.title')}</h1>
          <p className='mt-0.5 text-sm text-neutral-500 dark:text-neutral-400'>
            {t('settings.description', { name: realm.name })}
          </p>
        </div>
        <span className='shrink-0 font-mono-ui text-[11px] text-neutral-400 dark:text-neutral-500'>
          {realm.id}
        </span>
      </div>

      <PageTabs tabs={tabs} value={tab}>
        <div className={tokens.page.blockGap}>
          {tab === 'general' && (
            <RealmGeneralTab
              realmName={realm.name}
              displayName={displayName}
              displayNameError={displayNameError}
              signingAlgorithm={signingAlgorithm}
              isMaster={isMaster}
              onDisplayNameChange={onDisplayNameChange}
              onDelete={onDeleteRealm}
            />
          )}

          {tab === 'login' &&
            (loginLoading ? (
              <div className='h-40 animate-pulse rounded bg-neutral-100 dark:bg-fk-raised' />
            ) : loginFailed ? (
              <div
                className={cn(tokens.surface.panel, 'grid place-items-center px-6 py-12')}
              >
                <p className='text-sm font-medium text-neutral-700 dark:text-neutral-300'>
                  {t('login.error.title')}
                </p>
                <p className='mt-1 max-w-sm text-center text-sm text-neutral-500 dark:text-neutral-400'>
                  {t('login.error.description')}
                </p>
                <Button
                  type='button'
                  variant='outline'
                  size='sm'
                  className='mt-4'
                  onClick={onRetryLoginSettings}
                >
                  {t('login.error.retry')}
                </Button>
              </div>
            ) : (
              <RealmLoginTab
                value={login}
                aliasesError={loginAliasesError}
                hasEnabledIdentityProvider={hasEnabledIdentityProvider}
                exemptRoleHasNoUsers={exemptRoleHasNoUsers}
                onChange={onLoginChange}
              />
            ))}

          {tab === 'tokens' && (
            <RealmTokensTab value={tokensValue} onChange={onTokensChange} />
          )}

          {tab === 'certificates' && <RealmCertificatesTab key={realm.name} {...certificates} />}

          {tab === 'mcp' && <RealmMcpTab value={mcp} ownerClients={mcpOwnerClients} onChange={onMcpChange} />}

          {tab === 'password-policy' &&
            (policyLoading ? (
              <div className='h-40 animate-pulse rounded bg-neutral-100 dark:bg-fk-raised' />
            ) : policyFailed ? (
              <div
                className={cn(tokens.surface.panel, 'grid place-items-center px-6 py-12')}
              >
                <p className='text-sm font-medium text-neutral-700 dark:text-neutral-300'>
                  {t('policy.error.title')}
                </p>
                <p className='mt-1 max-w-sm text-center text-sm text-neutral-500 dark:text-neutral-400'>
                  {t('policy.error.description')}
                </p>
              </div>
            ) : (
              <RealmPasswordPolicyTab
                value={policy}
                errors={policyErrors}
                onChange={onPolicyChange}
              />
            ))}

          {tab === 'maintenance' && (
            <RealmMaintenanceTab
              users={maintenanceUsers}
              onSearchUsers={onSearchMaintenanceUsers}
              isSearchingUsers={isSearchingMaintenanceUsers}
              roles={maintenanceRoles}
              onSearchRoles={onSearchMaintenanceRoles}
              isSearchingRoles={isSearchingMaintenanceRoles}
              selectedUserIds={whitelistedUserIds}
              selectedRoleIds={whitelistedRoleIds}
              onUsersChange={onWhitelistedUsersChange}
              onRolesChange={onWhitelistedRolesChange}
            />
          )}

          {tab === 'keys' && <RealmSigningKeysTab {...signingKeys} />}
        </div>
      </PageTabs>

      <SaveBar
        show={dirtyCount > 0}
        title={t('settings.save.title', { count: dirtyCount })}
        description={t('settings.save.description')}
        onCancel={onDiscard}
        cancelLabel={t('settings.save.cancel')}
        actions={[
          {
            label: t('settings.save.action'),
            onClick: onSave,
            variant: canSave ? 'default' : 'secondary',
          },
        ]}
      />
    </PageShell>
  )
}
