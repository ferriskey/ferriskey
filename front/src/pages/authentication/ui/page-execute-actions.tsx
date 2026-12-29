import { useState } from 'react'
import type { UseFormReturn } from 'react-hook-form'
import { useTranslation } from 'react-i18next'
import { Link } from 'react-router'
import { toast } from 'sonner'
import {
  AlertTriangle,
  Check,
  CheckCircle,
  Copy,
  Fingerprint,
  KeyRound,
  Loader2,
  ShieldCheck,
} from 'lucide-react'
import { QRCodeSVG } from 'qrcode.react'
import { REGEXP_ONLY_DIGITS } from 'input-otp'
import type { Schemas } from '@/api/api.client'
import type { PublicPasswordPolicy } from '@/api/password-policy.api'
import { Button } from '@/components/ui/button'
import { Form, FormControl, FormField, FormItem } from '@/components/ui/form'
import { InputOTP, InputOTPGroup, InputOTPSlot } from '@/components/ui/input-otp'
import { InputText } from '@/components/ui/input-text'
import { Separator } from '@/components/ui/separator'
import { Skeleton } from '@/components/ui/skeleton'
import { BasicSpinner } from '@/components/ui/spinner'
import { cn } from '@/lib/utils'
import AuthShell from '../components/auth-shell'
import PasswordRequirements from '../components/password-requirements'
import { AUTH_NAMESPACE } from '../constants'
import type { UpdatePasswordSchema } from '../schemas/update-password.schema'
import type { VerifyOtpSchema } from '../schemas/verify-otp.schema'

type RequiredAction = Schemas.RequiredAction

const QR_BACKGROUND_COLOR = 'transparent'
const QR_FOREGROUND_COLOR = 'currentColor'

export type ExecuteActionsPhase = 'loading' | 'active' | 'completing' | 'expired' | 'error'

export interface PageExecuteActionsProps {
  realmName: string
  phase: ExecuteActionsPhase
  currentAction: RequiredAction | null
  completedActions: RequiredAction[]
  remainingActions: RequiredAction[]
  errorMessage: string | null
  passwordForm: UseFormReturn<UpdatePasswordSchema>
  passwordPolicy: PublicPasswordPolicy
  onSubmitPassword: () => void
  isPasswordPending: boolean
  otpForm: UseFormReturn<VerifyOtpSchema>
  otpSecret?: string
  otpQrCodeUrl?: string
  otpSetupError?: boolean
  onRetryOtpSetup?: () => void
  onSubmitOtp: (values: VerifyOtpSchema) => void
  isOtpPending: boolean
  onRegisterPasskey: () => void
  isPasskeyLoading: boolean
  onRetry?: () => void
}

export default function PageExecuteActions({
  realmName,
  phase,
  currentAction,
  completedActions,
  remainingActions,
  errorMessage,
  passwordForm,
  passwordPolicy,
  onSubmitPassword,
  isPasswordPending,
  otpForm,
  otpSecret,
  otpQrCodeUrl,
  otpSetupError,
  onRetryOtpSetup,
  onSubmitOtp,
  isOtpPending,
  onRegisterPasskey,
  isPasskeyLoading,
  onRetry,
}: PageExecuteActionsProps) {
  const { t } = useTranslation(AUTH_NAMESPACE)
  const [secretCopied, setSecretCopied] = useState(false)

  const orderedSteps = [...completedActions, ...remainingActions]

  const copySecret = async () => {
    if (!otpSecret) return
    try {
      await navigator.clipboard.writeText(otpSecret)
      setSecretCopied(true)
      setTimeout(() => setSecretCopied(false), 2000)
    } catch {
      toast.error(t('configure_otp.copy_failed'))
    }
  }

  if (phase === 'loading') {
    return (
      <AuthShell title={t('execute_actions.title')}>
        <div className='flex flex-col items-center gap-4 py-6'>
          <Loader2 className='h-6 w-6 animate-spin text-muted-foreground' />
          <p className='text-center text-sm text-muted-foreground'>
            {t('execute_actions.loading')}
          </p>
        </div>
      </AuthShell>
    )
  }

  if (phase === 'completing') {
    return (
      <AuthShell title={t('execute_actions.completing.title')}>
        <div className='flex flex-col items-center gap-4 py-6'>
          <div className='flex h-12 w-12 items-center justify-center rounded-full bg-emerald-500/10'>
            <CheckCircle className='h-6 w-6 text-emerald-600 dark:text-emerald-400' />
          </div>
          <p className='text-center text-sm text-muted-foreground'>
            {t('execute_actions.completing.description')}
          </p>
        </div>
      </AuthShell>
    )
  }

  if (phase === 'error') {
    return (
      <AuthShell title={t('execute_actions.error.title')}>
        <div className='flex flex-col items-center gap-4 py-4'>
          <div className='flex h-12 w-12 items-center justify-center rounded-full bg-destructive/10'>
            <AlertTriangle className='h-6 w-6 text-destructive' />
          </div>
          <p className='text-center text-sm text-muted-foreground'>
            {errorMessage ?? t('execute_actions.error.description')}
          </p>
          {onRetry && (
            <Button type='button' onClick={onRetry}>
              {t('execute_actions.error.retry')}
            </Button>
          )}
          <Link
            to={`/realms/${realmName}/authentication/login`}
            className='text-sm font-semibold text-foreground underline underline-offset-4'
          >
            {t('execute_actions.expired.back_to_login')}
          </Link>
        </div>
      </AuthShell>
    )
  }

  if (phase === 'expired' || !currentAction) {
    return (
      <AuthShell title={t('execute_actions.expired.title')}>
        <div className='flex flex-col items-center gap-4 py-4'>
          <div className='flex h-12 w-12 items-center justify-center rounded-full bg-amber-500/10'>
            <AlertTriangle className='h-6 w-6 text-amber-600 dark:text-amber-400' />
          </div>
          <p className='text-center text-sm text-muted-foreground'>
            {errorMessage ?? t('execute_actions.expired.description')}
          </p>
          <Link
            to={`/realms/${realmName}/authentication/login`}
            className='text-sm font-semibold text-foreground underline underline-offset-4'
          >
            {t('execute_actions.expired.back_to_login')}
          </Link>
        </div>
      </AuthShell>
    )
  }

  const titleByAction: Record<RequiredAction, string> = {
    update_password: t('update_password.title'),
    configure_otp: t('configure_otp.title'),
    configure_passkey: t('configure_passkey.title'),
    verify_email: t('verify_email.title'),
  }

  const descriptionByAction: Record<RequiredAction, string> = {
    update_password: t('update_password.description'),
    configure_otp: t('configure_otp.description'),
    configure_passkey: t('configure_passkey.description'),
    verify_email: t('verify_email.description'),
  }

  const passwordValue = passwordForm.watch('password') ?? ''

  return (
    <AuthShell
      title={titleByAction[currentAction]}
      description={descriptionByAction[currentAction]}
    >
      <div className='flex flex-col gap-6'>
        {orderedSteps.length > 1 && (
          <ol
            className='flex flex-wrap items-center gap-2 rounded-lg border border-border bg-muted/30 p-3'
            aria-label={t('execute_actions.progress_label')}
          >
            {orderedSteps.map((action, index) => {
              const isDone = completedActions.includes(action)
              const isCurrent = action === currentAction
              return (
                <li
                  key={action}
                  className={cn(
                    'flex items-center gap-1.5 rounded-full px-2.5 py-1 text-xs font-medium',
                    isDone && 'bg-emerald-500/10 text-emerald-700 dark:text-emerald-400',
                    isCurrent && 'bg-primary text-primary-foreground',
                    !isDone && !isCurrent && 'bg-background text-muted-foreground'
                  )}
                >
                  {isDone ? (
                    <Check className='h-3 w-3 shrink-0' />
                  ) : (
                    <span className='tnum'>{index + 1}.</span>
                  )}
                  <span>{t(`execute_actions.actions.${action}`)}</span>
                </li>
              )
            })}
          </ol>
        )}

        {errorMessage && (
          <div className='rounded-md border border-destructive/30 bg-destructive/10 px-4 py-3 text-sm text-destructive'>
            {errorMessage}
          </div>
        )}

        {currentAction === 'update_password' && (
          <Form {...passwordForm}>
            <form method='post' onSubmit={onSubmitPassword}>
              <div className='flex flex-col gap-6'>
                <div className='grid gap-3'>
                  <FormField
                    control={passwordForm.control}
                    name='password'
                    render={({ field }) => (
                      <InputText
                        {...field}
                        label={t('update_password.password_label')}
                        name='password'
                        type='password'
                        className='w-full'
                        error={passwordForm.formState.errors.password?.message}
                      />
                    )}
                  />
                  <PasswordRequirements password={passwordValue} policy={passwordPolicy} />
                </div>

                <div className='grid gap-3'>
                  <FormField
                    control={passwordForm.control}
                    name='confirmPassword'
                    render={({ field }) => (
                      <InputText
                        {...field}
                        label={t('update_password.confirm_label')}
                        name='confirmPassword'
                        type='password'
                        className='w-full'
                        error={passwordForm.formState.errors.confirmPassword?.message}
                      />
                    )}
                  />
                </div>

                <Button
                  type='submit'
                  className='w-full rounded-lg py-5 text-sm'
                  disabled={isPasswordPending || passwordForm.formState.isSubmitting}
                >
                  {isPasswordPending
                    ? t('update_password.submitting')
                    : t('update_password.submit')}
                </Button>
              </div>
            </form>
          </Form>
        )}

        {currentAction === 'configure_otp' && (
          <Form {...otpForm}>
            <form method='post' onSubmit={otpForm.handleSubmit(onSubmitOtp)}>
              <div className='flex flex-col gap-6'>
                <OtpStep number={1} title={t('configure_otp.step_app.title')}>
                  <p className='text-sm text-muted-foreground'>
                    {t('configure_otp.step_app.description')}
                  </p>
                </OtpStep>

                <Separator />

                <OtpStep number={2} title={t('configure_otp.step_qr.title')}>
                  {otpSetupError ? (
                    <div className='flex flex-col items-center gap-3 rounded-lg border border-destructive/30 bg-destructive/10 p-4 text-center'>
                      <p className='text-sm text-destructive'>{t('configure_otp.setup_failed')}</p>
                      {onRetryOtpSetup && (
                        <Button type='button' variant='outline' size='sm' onClick={onRetryOtpSetup}>
                          {t('execute_actions.error.retry')}
                        </Button>
                      )}
                    </div>
                  ) : (
                    <>
                      <div className='flex justify-center rounded-lg border bg-background p-4'>
                        {otpQrCodeUrl ? (
                          <QRCodeSVG
                            value={otpQrCodeUrl}
                            size={160}
                            bgColor={QR_BACKGROUND_COLOR}
                            fgColor={QR_FOREGROUND_COLOR}
                          />
                        ) : (
                          <Skeleton className='h-40 w-40' />
                        )}
                      </div>
                      <div className='space-y-2'>
                        <p className='text-xs text-muted-foreground'>
                          {t('configure_otp.step_qr.manual')}
                        </p>
                        <div className='flex items-center gap-2'>
                          {otpSecret ? (
                            <code className='flex-1 break-all rounded-md bg-muted p-2 font-mono text-xs'>
                              {otpSecret}
                            </code>
                          ) : (
                            <Skeleton className='h-8 w-full' />
                          )}
                          <Button
                            type='button'
                            variant='outline'
                            size='sm'
                            aria-label={t('configure_otp.step_qr.copy_label')}
                            onClick={() => {
                              void copySecret()
                            }}
                            className='shrink-0'
                          >
                            {secretCopied ? (
                              <CheckCircle className='h-4 w-4 text-green-500' />
                            ) : (
                              <Copy className='h-4 w-4' />
                            )}
                          </Button>
                        </div>
                        {onRetryOtpSetup && (
                          <div className='flex justify-end'>
                            <Button
                              type='button'
                              variant='link'
                              size='sm'
                              className='h-auto px-0 text-xs text-muted-foreground'
                              onClick={onRetryOtpSetup}
                            >
                              {t('configure_otp.step_qr.regenerate')}
                            </Button>
                          </div>
                        )}
                      </div>
                    </>
                  )}
                </OtpStep>

                <Separator />

                <OtpStep number={3} title={t('configure_otp.step_verify.title')}>
                  <div className='flex flex-col items-center gap-3'>
                    <FormField
                      control={otpForm.control}
                      name='pin'
                      render={({ field }) => (
                        <FormItem>
                          <FormControl>
                            <InputOTP {...field} maxLength={6} pattern={REGEXP_ONLY_DIGITS}>
                              <div className='flex items-center gap-1 sm:gap-3'>
                                {[0, 1, 2, 3, 4, 5].map((slotIndex) => (
                                  <InputOTPGroup key={slotIndex}>
                                    <InputOTPSlot
                                      className='h-10 w-9 sm:h-11 sm:w-11'
                                      index={slotIndex}
                                    />
                                  </InputOTPGroup>
                                ))}
                              </div>
                            </InputOTP>
                          </FormControl>
                        </FormItem>
                      )}
                    />
                  </div>
                  <FormField
                    control={otpForm.control}
                    name='deviceName'
                    render={({ field }) => (
                      <InputText
                        label={t('configure_otp.step_verify.device_label')}
                        name='deviceName'
                        value={field.value}
                        onChange={field.onChange}
                        className='w-full'
                      />
                    )}
                  />
                  <div className='flex items-start gap-2 rounded-md border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400'>
                    <ShieldCheck className='mt-0.5 h-4 w-4 shrink-0' />
                    <span>{t('configure_otp.step_verify.backup_hint')}</span>
                  </div>
                </OtpStep>

                <Button
                  type='submit'
                  className='w-full rounded-lg py-5 text-sm'
                  disabled={!otpForm.formState.isValid || isOtpPending}
                >
                  {t('configure_otp.submit')}
                </Button>
              </div>
            </form>
          </Form>
        )}

        {currentAction === 'configure_passkey' && (
          <div className='flex flex-col gap-6'>
            <div className='flex flex-col items-center gap-3'>
              <div className='flex h-12 w-12 items-center justify-center rounded-full bg-primary/10'>
                <Fingerprint className='h-6 w-6 text-primary' />
              </div>
            </div>

            <div className='space-y-3 rounded-lg border border-border bg-muted/30 p-4'>
              <div className='flex items-start gap-3'>
                <ShieldCheck className='mt-0.5 h-5 w-5 shrink-0 text-primary' />
                <div>
                  <p className='text-sm font-medium text-foreground'>
                    {t('configure_passkey.benefits.secure.title')}
                  </p>
                  <p className='text-xs text-muted-foreground'>
                    {t('configure_passkey.benefits.secure.description')}
                  </p>
                </div>
              </div>
              <div className='flex items-start gap-3'>
                <Fingerprint className='mt-0.5 h-5 w-5 shrink-0 text-primary' />
                <div>
                  <p className='text-sm font-medium text-foreground'>
                    {t('configure_passkey.benefits.portable.title')}
                  </p>
                  <p className='text-xs text-muted-foreground'>
                    {t('configure_passkey.benefits.portable.description')}
                  </p>
                </div>
              </div>
            </div>

            <Button
              type='button'
              className='w-full rounded-lg py-5 text-sm'
              onClick={onRegisterPasskey}
              disabled={isPasskeyLoading}
            >
              {isPasskeyLoading ? (
                <div className='flex items-center gap-2'>
                  <BasicSpinner />
                  <span>{t('configure_passkey.submitting')}</span>
                </div>
              ) : (
                <>
                  <KeyRound className='mr-2 h-4 w-4' />
                  {t('configure_passkey.submit')}
                </>
              )}
            </Button>
          </div>
        )}
      </div>
    </AuthShell>
  )
}

function OtpStep({
  number,
  title,
  children,
}: {
  number: number
  title: string
  children: React.ReactNode
}) {
  return (
    <div className='space-y-3'>
      <div className='flex items-center gap-3'>
        <div className='flex h-6 w-6 shrink-0 items-center justify-center rounded-full bg-primary text-xs font-semibold text-primary-foreground'>
          {number}
        </div>
        <h2 className='text-sm font-semibold text-foreground'>{title}</h2>
      </div>
      <div className='space-y-3 sm:pl-9'>{children}</div>
    </div>
  )
}
