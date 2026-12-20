import { useNavigate, useParams } from 'react-router'
import type { RouterParams } from '@/routes/router.ts'
import UpdatePassword from '@/pages/authentication/ui/execution/update-password.tsx'
import { useUpdatePassword } from '@/api/trident.api'
import { useForm } from 'react-hook-form'
import { zodResolver } from '@hookform/resolvers/zod'
import type {
  UpdatePasswordSchema} from '../../schemas/update-password.schema'
import {
  buildUpdatePasswordSchema
} from '../../schemas/update-password.schema'
import { Form } from '@/components/ui/form'
import { useMemo } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { usePublicPasswordPolicy } from '@/api/password-policy.api'
import { passwordPolicyRequirements } from '@/lib/password-policy'
import {
  apiErrorMessage,
  apiErrorReason,
  partitionFieldErrors,
  validationErrorsFrom,
} from '@/lib/api-error'
import { AUTH_NAMESPACE } from '../../constants'
import { continueLogin } from '../../utils/continue-login'
import { followServerRedirect } from '@/lib/follow-server-redirect'
import { useOAuthParams } from '../../hooks/use-oauth-params'

const LOGIN_ALREADY_COMPLETED = 'login_already_completed'

const FIELD_BY_API_FIELD: Record<string, keyof UpdatePasswordSchema> = {
  password: 'password',
  value: 'password',
}

export default function UpdatePasswordFeature() {
  const { realm_name } = useParams<RouterParams>()
  const { t } = useTranslation(AUTH_NAMESPACE)
  const { mutateAsync: updatePassword } = useUpdatePassword()
  const navigate = useNavigate()
  const { getOAuthParams } = useOAuthParams()

  const { data: passwordPolicy } = usePublicPasswordPolicy(realm_name)
  const schema = useMemo(() => buildUpdatePasswordSchema(passwordPolicy), [passwordPolicy])
  const requirements = passwordPolicyRequirements(passwordPolicy)

  const form = useForm<UpdatePasswordSchema>({
    resolver: zodResolver(schema),
    defaultValues: {
      password: '',
      confirmPassword: ''
    }
  })

  // Awaited so the form stays submitting until the answer is in: a second
  // submit would otherwise race the first one on the same step token.
  const handleClick = form.handleSubmit(async (payload) => {
    try {
      const response = await updatePassword({
        realm: realm_name ?? 'master',
        data: {
          value: payload.password,
        },
      })

      if (response.already_updated) {
        toast.info(t('update_password.already_updated'))
      }
      continueLogin(response, navigate, realm_name)
    } catch (error) {
      // This login has nothing left to ask: the form can never pass, so start
      // the login again instead of leaving the user on it.
      if (apiErrorReason(error) === LOGIN_ALREADY_COMPLETED) {
        try {
          const { query, realm } = await getOAuthParams()
          followServerRedirect(
            `${window.apiUrl}/realms/${realm}/protocol/openid-connect/auth?${query}`,
          )
          return
        } catch {
          // Fall through to the message below.
        }
      }

      const fieldErrors = validationErrorsFrom(error)
      const { byField, unattached } = partitionFieldErrors(
        fieldErrors,
        (field) => FIELD_BY_API_FIELD[field]
      )

      for (const [field, message] of byField) {
        form.setError(field, { type: 'server', message })
      }

      if (fieldErrors.length === 0 || unattached.length > 0) {
        toast.error(
          unattached.join(' — ') || apiErrorMessage(error, t('update_password.failed'))
        )
      }
    }
  })

  return (
    <Form {...form}>
      <UpdatePassword handleClick={handleClick} requirements={requirements} />
    </Form>
  )
}
