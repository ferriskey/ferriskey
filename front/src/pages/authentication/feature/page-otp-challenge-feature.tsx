import { useLocation, useNavigate, useParams } from 'react-router'
import PageOtpChallenge from '../ui/page-otp-challenge'
import type { RouterParams } from '@/routes/router'
import { useChallengeOtp } from '@/api/trident.api'
import { useForm } from 'react-hook-form'
import type { ChallengeOtpSchema } from '../schemas/challange-otp.schema'
import { challengeOtpSchema } from '../schemas/challange-otp.schema'
import { zodResolver } from '@hookform/resolvers/zod'
import { Form } from '@/components/ui/form'
import { useEffect } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { AUTH_NAMESPACE } from '../constants'
import { continueLogin } from '../utils/continue-login'
import { withAuthFlow } from '@/lib/auth-flow-query'
import { apiErrorMessage, apiErrorReason, validationErrorsFrom } from '@/lib/api-error'

export default function PageOtpChallengeFeature() {
  const { realm_name } = useParams<RouterParams>()
  const { t } = useTranslation(AUTH_NAMESPACE)
  const { state, search } = useLocation()
  const navigate = useNavigate()
  const { mutate: challengeOtp, data: challengeOtpData, isPending, error } = useChallengeOtp()

  const email = (state as { email?: string | null } | null)?.email ?? ''

  const form = useForm<ChallengeOtpSchema>({
    resolver: zodResolver(challengeOtpSchema),
    defaultValues: {
      code: '',
    },
  })

  const handleCancelClick = () => {
    navigate(withAuthFlow(`/realms/${realm_name}/authentication/login`, search))
  }

  const handleClick = (values: ChallengeOtpSchema) => {
    challengeOtp({
      data: {
        code: values.code,
      },
      realm: realm_name,
    })
  }

  useEffect(() => {
    continueLogin(challengeOtpData, navigate, realm_name)
  }, [challengeOtpData, navigate, realm_name])

  useEffect(() => {
    if (error) {
      const message =
        apiErrorReason(error) === 'bad_request' && validationErrorsFrom(error).length === 0
          ? t('otp.invalid')
          : apiErrorMessage(error, t('otp.invalid'))
      toast.error(message)
    }
  }, [error, t])

  return (
    <Form {...form}>
      <PageOtpChallenge
        handleCancelClick={handleCancelClick}
        handleClick={handleClick}
        email={email}
        isLoading={isPending}
      />
    </Form>
  )
}
