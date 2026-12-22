import { useMutation, useQuery } from '@tanstack/react-query'
import type { BaseQuery } from '.'
import type { Schemas } from './api.client'

export const useSetupOtp = ({ realm, enabled = true }: BaseQuery & { enabled?: boolean }) => {
  return useQuery({
    queryKey: ['setup-otp', realm ?? 'master'],
    queryFn: async (): Promise<Schemas.SetupOtpResponse> => {
      return window.tanstackApi.client.get('/realms/{realm_name}/login-actions/setup-otp', {
        path: { realm_name: realm ?? 'master' },
      })
    },
    enabled,
  })
}

export interface VerifyOtpRequest {
  data: Schemas.OtpVerifyRequest
}

export const useVerifyOtp = () => {
  return useMutation({
    mutationFn: async ({ realm, data }: BaseQuery & VerifyOtpRequest) => {
      return window.tanstackApi.client.post('/realms/{realm_name}/login-actions/verify-otp', {
        path: { realm_name: realm ?? 'master' },
        body: data,
      })
    },
  })
}

export interface MutationChallengeOtpRequest {
  data: Schemas.ChallengeOtpRequest
}

export const useChallengeOtp = () => {
  return useMutation({
    mutationFn: async ({
      realm,
      data,
    }: BaseQuery & MutationChallengeOtpRequest): Promise<Schemas.ChallengeOtpResponse> => {
      return window.tanstackApi.client.post('/realms/{realm_name}/login-actions/challenge-otp', {
        path: { realm_name: realm ?? 'master' },
        body: data,
      })
    },
  })
}

export const useSendMagicLink = () => {
  return useMutation({
    ...window.tanstackApi.mutation('post', '/realms/{realm_name}/login-actions/send-magic-link')
      .mutationOptions,
  })
}

export const useVerifyMagicLink = () => {
  return useMutation({
    ...window.tanstackApi.mutation('get', '/realms/{realm_name}/login-actions/verify-magic-link')
      .mutationOptions,
  })
}

export interface UpdatePasswordRequest {
  data: Schemas.UpdatePasswordRequest
}

export const useUpdatePassword = () => {
  return useMutation({
    mutationFn: async ({ realm, data }: BaseQuery & UpdatePasswordRequest) => {
      return window.tanstackApi.client.post('/realms/{realm_name}/login-actions/update-password', {
        path: { realm_name: realm ?? 'master' },
        body: data,
      })
    },
  })
}

export const useStartExecuteActions = () => {
  return useMutation({
    ...window.tanstackApi.mutation(
      'post',
      '/realms/{realm_name}/login-actions/execute-actions/start'
    ).mutationOptions,
  })
}

export const useExecuteActionUpdatePassword = () => {
  return useMutation({
    ...window.tanstackApi.mutation(
      'post',
      '/realms/{realm_name}/login-actions/execute-actions/update-password'
    ).mutationOptions,
  })
}

export const useExecuteActionSetupOtp = ({
  realm,
  enabled = true,
}: BaseQuery & { enabled?: boolean }) => {
  return useQuery({
    queryKey: ['execute-actions-setup-otp', realm ?? 'master'],
    queryFn: async (): Promise<Schemas.SetupOtpResponse> => {
      return window.tanstackApi.client.get(
        '/realms/{realm_name}/login-actions/execute-actions/setup-otp',
        {
          path: { realm_name: realm ?? 'master' },
        }
      )
    },
    enabled,
    refetchOnReconnect: false,
  })
}

export const useExecuteActionVerifyOtp = () => {
  return useMutation({
    ...window.tanstackApi.mutation(
      'post',
      '/realms/{realm_name}/login-actions/execute-actions/verify-otp'
    ).mutationOptions,
  })
}

export const useExecuteActionWebauthnCreateOptions = () => {
  return useMutation({
    ...window.tanstackApi.mutation(
      'post',
      '/realms/{realm_name}/login-actions/execute-actions/webauthn-create-options'
    ).mutationOptions,
  })
}

export const useExecuteActionWebauthnCreate = () => {
  return useMutation({
    ...window.tanstackApi.mutation(
      'post',
      '/realms/{realm_name}/login-actions/execute-actions/webauthn-create'
    ).mutationOptions,
  })
}
