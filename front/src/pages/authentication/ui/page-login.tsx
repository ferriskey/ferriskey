import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Form, FormField } from '@/components/ui/form'
import type { UseFormReturn } from 'react-hook-form'
import { Trans, useTranslation } from 'react-i18next'
import type { AuthenticateSchema } from '@/pages/authentication/feature/page-login-feature'
import type { MagicLinkSchema } from '@/pages/authentication/schemas/magic-link.schema'
import { InputText } from '@/components/ui/input-text'
import { Link, useLocation, useParams } from 'react-router'
import { withAuthFlow } from '@/lib/auth-flow-query'
import type { Schemas } from '@/api/api.client'
type RealmLoginSetting = Schemas.RealmLoginSetting
import { LoginProviders } from './login-providers'
import LoaderSpinner from '@/components/ui/loader-spinner'
import { Separator } from '@/components/ui/separator'
import { ArrowLeft, KeyRound, Mail, ShieldAlert, Wrench } from 'lucide-react'
import { AUTH_NAMESPACE } from '../constants'
import AuthShell, { AuthShellCenter } from '../components/auth-shell'
import {
  canShowForgotPassword,
  canShowRegistration,
  type LoginStep,
} from '../utils/login-flow'

export type MagicLinkStep = 'idle' | 'form' | 'sent'

export interface PageLoginProps {
  form: UseFormReturn<AuthenticateSchema>
  onSubmit: (data: AuthenticateSchema) => void
  loginStep?: LoginStep
  identifiedUsername?: string | null
  isIdentifying?: boolean
  isAuthenticating?: boolean
  onBackToIdentifier?: () => void
  isError?: boolean
  isLoading?: boolean
  loginSettings?: RealmLoginSetting
  errorMessage?: string | null
  isMaintenanceError?: boolean
  onPasskeyLogin?: () => void
  isPasskeyLoading?: boolean
  onMagicLinkLogin?: () => void
  isMagicLinkLoading?: boolean
  magicLinkStep?: MagicLinkStep
  magicLinkForm?: UseFormReturn<MagicLinkSchema>
  onMagicLinkSubmit?: (data: MagicLinkSchema) => void
  onMagicLinkBack?: () => void
}

export default function PageLogin({
  form,
  onSubmit,
  loginStep = 'credentials',
  identifiedUsername,
  isIdentifying,
  isAuthenticating,
  onBackToIdentifier,
  isError,
  isLoading,
  loginSettings,
  errorMessage,
  isMaintenanceError,
  onPasskeyLogin,
  isPasskeyLoading,
  onMagicLinkLogin,
  isMagicLinkLoading,
  magicLinkStep,
  magicLinkForm,
  onMagicLinkSubmit,
  onMagicLinkBack,
}: PageLoginProps) {
  const { realm_name } = useParams()
  const { search } = useLocation()
  const { t } = useTranslation(AUTH_NAMESPACE)

  if (isError) return <ErrorMessage />
  if (isLoading) return <LoadingMessage />
  if (!loginSettings) return null

  const providers = loginSettings.identity_providers ?? []
  const isIdentifierFirst = loginStep !== 'credentials'
  const showForgotPassword = canShowForgotPassword(
    Boolean(loginSettings.forgot_password_enabled),
    loginStep
  )
  const showRegistration = canShowRegistration(
    Boolean(loginSettings.user_registration_enabled),
    loginSettings.password_login_enabled ?? true
  )

  const aliases = loginSettings.login_aliases ?? ['username']
  const identifierLabel =
    aliases.length > 1
      ? t('login.identifier.username_or_email')
      : aliases[0] === 'email'
        ? t('login.identifier.email')
        : t('login.identifier.username')

  const errorBanner = errorMessage && (
    isMaintenanceError ? (
      <div className='rounded-md border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400 flex items-start gap-2'>
        <Wrench className='h-4 w-4 mt-0.5 shrink-0' />
        <span>{errorMessage}</span>
      </div>
    ) : (
      <div className='rounded-md border border-destructive/30 bg-destructive/10 px-3 py-2 text-xs text-destructive'>
        {errorMessage}
      </div>
    )
  )

  return (
    <AuthShell
      title={
        loginSettings.display_name?.trim()
          ? loginSettings.display_name
          : (realm_name?.toUpperCase() ?? t('login.title'))
      }
    >
      {magicLinkStep === 'form' && magicLinkForm && onMagicLinkSubmit ? (
        <MagicLinkFormView
          form={magicLinkForm}
          onSubmit={onMagicLinkSubmit}
          onBack={onMagicLinkBack}
          isLoading={isMagicLinkLoading}
        />
      ) : magicLinkStep === 'sent' ? (
        <MagicLinkSentView onBack={onMagicLinkBack} />
      ) : (
        <Form {...form}>
          <form method='post' onSubmit={form.handleSubmit(onSubmit)}>
            <div className='flex flex-col gap-5'>
              {isIdentifierFirst ? (
                <>
                  {providers.length > 0 && (
                    <div className='grid gap-2'>
                      <LoginProviders providers={providers} showSeparator={false} />
                    </div>
                  )}
                  {onPasskeyLogin && (
                    <Button
                      type='button'
                      variant='outline'
                      className='h-10 w-full rounded-lg text-sm'
                      onClick={onPasskeyLogin}
                      disabled={isPasskeyLoading}
                    >
                      <KeyRound className='mr-2 h-4 w-4' />
                      {t('login.passkey')}
                    </Button>
                  )}
                  {(providers.length > 0 || onPasskeyLogin) && (
                    <div className='relative text-center text-xs after:absolute after:inset-0 after:top-1/2 after:z-0 after:flex after:items-center after:border-t after:border-border'>
                      <span className='relative z-10 bg-card px-2 text-muted-foreground'>
                        {t('login.break_glass_separator')}
                      </span>
                    </div>
                  )}
                  {errorBanner}
                  {loginStep === 'identifier' ? (
                    <>
                      <div className='grid gap-2'>
                        <FormField
                          control={form.control}
                          name='username'
                          render={({ field }) => (
                            <InputText
                              {...field}
                              label={identifierLabel}
                              name='username'
                              className='w-full'
                              autoComplete={
                                loginSettings?.passkey_enabled ? 'username webauthn' : 'username'
                              }
                              error={form.formState.errors.username?.message}
                            />
                          )}
                        />
                      </div>
                      <Button
                        type='submit'
                        className='h-10 w-full rounded-lg text-sm'
                        disabled={isIdentifying}
                      >
                        {isIdentifying ? t('login.continuing') : t('login.continue')}
                      </Button>
                    </>
                  ) : (
                    <>
                      <div className='flex items-center justify-between gap-2 rounded-md border border-border bg-muted/40 px-3 py-2 text-xs'>
                        <span className='truncate font-medium text-foreground'>
                          {identifiedUsername}
                        </span>
                        {onBackToIdentifier && (
                          <button
                            type='button'
                            onClick={onBackToIdentifier}
                            className='shrink-0 font-medium text-muted-foreground underline-offset-4 transition hover:text-foreground hover:underline'
                          >
                            {t('login.change_account')}
                          </button>
                        )}
                      </div>
                      <div className='grid gap-2'>
                        <FormField
                          control={form.control}
                          name='password'
                          render={({ field }) => (
                            <InputText
                              {...field}
                              label={t('login.password')}
                              name='password'
                              type='password'
                              className='w-full'
                              autoComplete='current-password'
                              error={form.formState.errors.password?.message}
                            />
                          )}
                        />
                        {(loginSettings?.remember_me_enabled || showForgotPassword) && (
                          <div className='flex items-center'>
                            {loginSettings?.remember_me_enabled && (
                              <FormField
                                control={form.control}
                                name='remember_me'
                                render={({ field }) => (
                                  <label className='flex items-center gap-2 text-xs text-muted-foreground'>
                                    <Checkbox
                                      checked={field.value}
                                      onCheckedChange={(checked) => field.onChange(checked === true)}
                                    />
                                    {t('login.remember_me')}
                                  </label>
                                )}
                              />
                            )}
                            {showForgotPassword && (
                              <Link
                                to={withAuthFlow('../forgot-password', search)}
                                className='ml-auto text-xs font-medium text-muted-foreground underline-offset-4 transition hover:text-foreground hover:underline'
                              >
                                {t('login.forgot_password')}
                              </Link>
                            )}
                          </div>
                        )}
                      </div>
                      <Button
                        type='submit'
                        className='h-10 w-full rounded-lg text-sm'
                        disabled={isAuthenticating}
                      >
                        {t('login.submit')}
                      </Button>
                    </>
                  )}
                  {showRegistration && (
                    <div className='text-center text-xs text-muted-foreground md:text-sm'>
                      <Trans
                        i18nKey={`${AUTH_NAMESPACE}:login.no_account`}
                        components={{
                          signup: (
                            <Link
                              to={withAuthFlow('../register', search)}
                              className='font-semibold text-foreground underline underline-offset-4'
                            />
                          ),
                        }}
                      />
                    </div>
                  )}
                </>
              ) : (
                <>
                  {errorBanner}
                  <div className='grid gap-2'>
                    <FormField
                      control={form.control}
                      name='username'
                      render={({ field }) => (
                        <InputText
                          {...field}
                          label={identifierLabel}
                          name='username'
                          className='w-full'
                          autoComplete={
                            loginSettings?.passkey_enabled ? 'username webauthn' : 'username'
                          }
                          error={form.formState.errors.username?.message}
                        />
                      )}
                    />
                    <FormField
                      control={form.control}
                      name='password'
                      render={({ field }) => (
                        <InputText
                          {...field}
                          label={t('login.password')}
                          name='password'
                          type='password'
                          className='w-full'
                          error={form.formState.errors.password?.message}
                        />
                      )}
                    />
                    {(loginSettings?.remember_me_enabled || showForgotPassword) && (
                      <div className='flex items-center'>
                        {loginSettings?.remember_me_enabled && (
                          <FormField
                            control={form.control}
                            name='remember_me'
                            render={({ field }) => (
                              <label className='flex items-center gap-2 text-xs text-muted-foreground'>
                                <Checkbox
                                  checked={field.value}
                                  onCheckedChange={(checked) => field.onChange(checked === true)}
                                />
                                {t('login.remember_me')}
                              </label>
                            )}
                          />
                        )}
                        {showForgotPassword && (
                          <Link
                            to={withAuthFlow('../forgot-password', search)}
                            className='ml-auto text-xs font-medium text-muted-foreground underline-offset-4 transition hover:text-foreground hover:underline'
                          >
                            {t('login.forgot_password')}
                          </Link>
                        )}
                      </div>
                    )}
                  </div>
                  <Button
                    type='submit'
                    className='h-10 w-full rounded-lg text-sm'
                    disabled={isAuthenticating}
                  >
                    {t('login.submit')}
                  </Button>
                  {(onPasskeyLogin || onMagicLinkLogin) && (
                    <>
                      <div className='relative'>
                        <Separator />
                        <span className='absolute left-1/2 top-1/2 -translate-x-1/2 -translate-y-1/2 bg-card px-2 text-xs text-muted-foreground'>
                          {t('login.separator')}
                        </span>
                      </div>
                      <div className='flex flex-col gap-2'>
                        {onPasskeyLogin && (
                          <Button
                            type='button'
                            variant='outline'
                            className='h-10 w-full rounded-lg text-sm'
                            onClick={onPasskeyLogin}
                            disabled={isPasskeyLoading}
                          >
                            <KeyRound className='mr-2 h-4 w-4' />
                            {t('login.passkey')}
                          </Button>
                        )}
                        {onMagicLinkLogin && (
                          <Button
                            type='button'
                            variant='outline'
                            className='h-10 w-full rounded-lg text-sm'
                            onClick={onMagicLinkLogin}
                            disabled={isMagicLinkLoading}
                          >
                            <Mail className='mr-2 h-4 w-4' />
                            {t('login.magic_link')}
                          </Button>
                        )}
                      </div>
                    </>
                  )}
                  <div className='space-y-3'>
                    <LoginProviders providers={providers} />
                    {showRegistration && (
                      <div className='text-center text-xs text-muted-foreground md:text-sm'>
                        <Trans
                          i18nKey={`${AUTH_NAMESPACE}:login.no_account`}
                          components={{
                            signup: (
                              <Link
                                to={withAuthFlow('../register', search)}
                                className='font-semibold text-foreground underline underline-offset-4'
                              />
                            ),
                          }}
                        />
                      </div>
                    )}
                  </div>
                </>
              )}
            </div>
          </form>
        </Form>
      )}
    </AuthShell>
  )
}

function MagicLinkFormView({
  form,
  onSubmit,
  onBack,
  isLoading,
}: {
  form: UseFormReturn<MagicLinkSchema>
  onSubmit: (data: MagicLinkSchema) => void
  onBack?: () => void
  isLoading?: boolean
}) {
  const { t } = useTranslation(AUTH_NAMESPACE)

  return (
    <AuthShell title={t('magic_link.form.title')} description={t('magic_link.form.description')}>
      <Form {...form}>
        <form method='post' onSubmit={form.handleSubmit(onSubmit)}>
          <div className='flex flex-col gap-5'>
            {onBack && (
              <button
                type='button'
                onClick={onBack}
                className='flex items-center gap-1 self-start text-xs text-muted-foreground transition hover:text-foreground'
              >
                <ArrowLeft className='h-3 w-3' />
                {t('actions.back_to_login')}
              </button>
            )}
            <FormField
              control={form.control}
              name='email'
              render={({ field }) => (
                <InputText
                  {...field}
                  label={t('magic_link.form.email_label')}
                  name='email'
                  type='email'
                  className='w-full'
                  autoComplete='email'
                  error={form.formState.errors.email?.message}
                />
              )}
            />
            <Button
              type='submit'
              className='h-10 w-full rounded-lg text-sm'
              disabled={isLoading}
            >
              {isLoading ? t('magic_link.form.submitting') : t('magic_link.form.submit')}
            </Button>
          </div>
        </form>
      </Form>
    </AuthShell>
  )
}

function MagicLinkSentView({ onBack }: { onBack?: () => void }) {
  const { t } = useTranslation(AUTH_NAMESPACE)

  return (
    <AuthShell title={t('magic_link.sent.title')} description={t('magic_link.sent.description')}>
      <div className='flex flex-col items-center gap-4 text-center'>
        <div className='flex h-11 w-11 items-center justify-center rounded-full bg-primary/10'>
          <Mail className='h-5 w-5 text-primary' />
        </div>
        <p className='text-xs text-muted-foreground'>{t('magic_link.sent.hint')}</p>
        {onBack && (
          <Button variant='outline' onClick={onBack} className='h-10 w-full rounded-lg text-sm'>
            <ArrowLeft className='mr-2 h-4 w-4' />
            {t('actions.back_to_login')}
          </Button>
        )}
      </div>
    </AuthShell>
  )
}

function ErrorMessage() {
  const { t } = useTranslation(AUTH_NAMESPACE)

  return (
    <AuthShellCenter>
      <div className='relative z-10 flex flex-col items-center justify-center'>
        <p className='text-lg font-semibold text-destructive'>{t('login.failure.title')}</p>
        <p className='text-muted-foreground'>{t('login.failure.description')}</p>
      </div>
    </AuthShellCenter>
  )
}

export function LoginErrorPage({ errorMessage }: { errorMessage: string }) {
  const { t } = useTranslation(AUTH_NAMESPACE)

  return (
    <AuthShell title={t('login.rejected.title')}>
      <div className='flex flex-col items-center gap-4 py-2'>
        <div className='flex h-10 w-10 items-center justify-center rounded-full bg-destructive/10'>
          <ShieldAlert className='h-5 w-5 text-destructive' />
        </div>
        <div className='space-y-1 text-center'>
          <p className='text-sm font-medium text-foreground'>{errorMessage}</p>
          <p className='text-xs text-muted-foreground'>{t('login.rejected.hint')}</p>
        </div>
      </div>
    </AuthShell>
  )
}

function LoadingMessage() {
  return (
    <AuthShellCenter>
      <LoaderSpinner />
    </AuthShellCenter>
  )
}
