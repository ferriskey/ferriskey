import { Button } from '@/components/kit/button'
import { InputOTP, InputOTPGroup, InputOTPSlot } from '@/components/ui/input-otp'
import { REGEXP_ONLY_DIGITS } from 'input-otp'
import type { ChallengeOtpSchema } from '../schemas/challange-otp.schema'
import { useFormContext } from 'react-hook-form'
import { Trans, useTranslation } from 'react-i18next'
import { FormControl, FormField, FormItem } from '@/components/ui/form'
import { BasicSpinner } from '@/components/ui/spinner'
import { AUTH_NAMESPACE, OTP_SLOT_CLASS } from '../constants'

import AuthShell from '../components/auth-shell'
export interface PageOtpChallengeProps {
  handleCancelClick: () => void
  handleClick: (values: ChallengeOtpSchema) => void
  email?: string
  isLoading?: boolean
}

export default function PageOtpChallenge({
  handleCancelClick,
  handleClick,
  email,
  isLoading,
}: PageOtpChallengeProps) {
  const form = useFormContext<ChallengeOtpSchema>()
  const { t } = useTranslation(AUTH_NAMESPACE)

  return (
    <AuthShell
      title={t('otp.title')}
      description={
        email ? (
          <Trans
            i18nKey={`${AUTH_NAMESPACE}:otp.description_for`}
            values={{ email }}
            components={{
              account: <span className='font-medium text-foreground' />,
            }}
          />
        ) : (
          t('otp.description')
        )
      }
    >
      <form method='post' onSubmit={form.handleSubmit(handleClick)}>
        <div className='flex flex-col gap-7'>
          <div className='flex flex-col items-center gap-3'>
            <FormField
              control={form.control}
              name='code'
              render={({ field }) => (
                <FormItem className='w-full'>
                  <FormControl>
                    <InputOTP {...field} maxLength={6} pattern={REGEXP_ONLY_DIGITS}>
                      <InputOTPGroup className='grid w-full grid-cols-6 gap-2'>
                        {[0, 1, 2, 3, 4, 5].map((index) => (
                          <InputOTPSlot key={index} index={index} className={OTP_SLOT_CLASS} />
                        ))}
                      </InputOTPGroup>
                    </InputOTP>
                  </FormControl>
                </FormItem>
              )}
            />
            <p className='text-xs text-muted-foreground'>{t('otp.hint')}</p>
          </div>

          <div className='flex flex-col gap-2'>
            <Button
              type='submit'
              className='h-12 w-full text-[15px]'
              disabled={!form.formState.isValid || isLoading}
            >
              {isLoading ? (
                <div className='flex items-center gap-2'>
                  <BasicSpinner />
                  <span>{t('otp.submitting')}</span>
                </div>
              ) : (
                t('otp.submit')
              )}
            </Button>
            <Button
              type='button'
              variant='outline'
              className='h-12 w-full text-[15px]'
              onClick={handleCancelClick}
            >
              {t('actions.cancel')}
            </Button>
          </div>
        </div>
      </form>
    </AuthShell>
  )
}
