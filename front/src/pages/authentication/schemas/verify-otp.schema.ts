import { z } from 'zod'
import { translate } from '@/lib/i18n'
import { AUTH_NAMESPACE } from '../constants'

export const verifyOtpSchema = z.object({
  pin: z.string().min(6, {
    error: () => translate(`${AUTH_NAMESPACE}:validation.otp_pin_length`),
  }),
  deviceName: z.string(),
})

export type VerifyOtpSchema = z.infer<typeof verifyOtpSchema>
