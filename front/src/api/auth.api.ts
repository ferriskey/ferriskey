import { useMutation, useQuery } from '@tanstack/react-query'
import { toast } from 'sonner'
import type { PostEndpoints, Schemas } from './api.client'
import { apiErrorReason, errorMessageFromBody, type ApiRequestError } from '@/lib/api-error'
import { translate } from '@/lib/i18n'

export const SESSION_EXPIRED_REASON = 'session_expired'

const TOKEN_PATH: keyof PostEndpoints = '/realms/{realm_name}/protocol/openid-connect/token'
const LOGOUT_PATH: keyof PostEndpoints = '/realms/{realm_name}/protocol/openid-connect/logout'
const REVOKE_TOKEN_PATH: keyof PostEndpoints = '/realms/{realm_name}/protocol/openid-connect/revoke'
const VERIFY_EMAIL_PATH: keyof PostEndpoints = '/realms/{realm_name}/login-actions/verify-email'
const RESEND_VERIFICATION_EMAIL_PATH = '/realms/{realm_name}/login-actions/resend-verification-email'

type PostParameters<Path extends keyof PostEndpoints> = PostEndpoints[Path] extends {
  parameters: infer Parameters
}
  ? Parameters
  : never

type PostResponse<Path extends keyof PostEndpoints> = PostEndpoints[Path] extends {
  response: infer Response
}
  ? Response
  : never

const postUrlEncoded = async <Path extends keyof PostEndpoints>(
  path: Path,
  params: Omit<PostParameters<Path>, 'body'> & { body: Record<string, unknown> }
): Promise<PostResponse<Path>> => {
  const formData = new URLSearchParams()

  Object.entries(params.body).forEach(([key, value]) => {
    if (value !== undefined && value !== null) {
      formData.append(key, String(value))
    }
  })

  return window.tanstackApi.client.post(path, {
    ...params,
    body: formData,
    header: {
      'Content-Type': 'application/x-www-form-urlencoded',
    },
    // typed-openapi models request bodies as JSON here, but these endpoints require
    // URLSearchParams (application/x-www-form-urlencoded) at runtime.
    // Keep this localized cast unless client body typings are updated for form-url.
  } as never) as Promise<PostResponse<Path>>
}

type AuthQueryParams = {
  response_type?: string
  client_id?: string
  redirect_uri?: string
  scope?: string
  state?: string
}

export interface AuthenticatePayload {
  data: Schemas.AuthenticateRequest
  realm: string
  clientId: string
}

export interface IdentifyPayload {
  data: Schemas.IdentifyRequest
  realm: string
}

const handleAuthFetchError = async (response: Response): Promise<never> => {
  let errorBody: Record<string, unknown> | undefined
  try {
    errorBody = await response.json()
  } catch {
    errorBody = undefined
  }

  const error: ApiRequestError = new Error(
    errorMessageFromBody(errorBody) ?? `HTTP ${response.status}: ${response.statusText}`
  )
  error.status = response.status
  error.data = errorBody

  if (apiErrorReason(error) === SESSION_EXPIRED_REASON) {
    toast.error(translate('common:session.login_expired'), {
      action: {
        label: translate('common:action.reload'),
        onClick: () => {
          window.location.reload()
        },
      },
    })
  }

  throw error
}

export interface AuthQuery {
  query: string
  realm: string
}

const parseAuthQuery = (query: string): AuthQueryParams => {
  const params = new URLSearchParams(query)

  return {
    response_type: params.get('response_type') ?? undefined,
    client_id: params.get('client_id') ?? undefined,
    redirect_uri: params.get('redirect_uri') ?? undefined,
    scope: params.get('scope') ?? undefined,
    state: params.get('state') ?? undefined,
  }
}

export const useAuthQuery = (params: AuthQuery) => {
  const query = parseAuthQuery(params.query)

  return useQuery(
    window.tanstackApi.get('/realms/{realm_name}/protocol/openid-connect/auth', {
      path: { realm_name: params.realm },
      query,
    }).queryOptions
  )
}

export const useAuthenticateMutation = () => {
  return useMutation({
    mutationFn: async (params: AuthenticatePayload): Promise<Schemas.AuthenticateResponse> => {
      const headers: Record<string, string> = {
        'Content-Type': 'application/json',
      }

      const url = new URL(`${window.apiUrl}/realms/${params.realm}/login-actions/authenticate`)
      url.searchParams.set('client_id', params.clientId)

      const response = await fetch(url, {
        method: 'POST',
        headers,
        credentials: 'include',
        body: JSON.stringify(params.data),
      })

      if (!response.ok) {
        await handleAuthFetchError(response)
      }

      return (await response.json()) as Schemas.AuthenticateResponse
    },
  })
}

export const useIdentifyMutation = () => {
  return useMutation({
    mutationFn: async (params: IdentifyPayload): Promise<Schemas.IdentifyResponse> => {
      const url = new URL(`${window.apiUrl}/realms/${params.realm}/login-actions/identify`)

      const response = await fetch(url, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
        },
        credentials: 'include',
        body: JSON.stringify(params.data),
      })

      if (!response.ok) {
        await handleAuthFetchError(response)
      }

      return (await response.json()) as Schemas.IdentifyResponse
    },
  })
}

export interface TokenPayload {
  data: Schemas.TokenRequestValidator
  realm: string
}

export const useTokenMutation = () => {
  return useMutation({
    //...window.tanstackApi.mutation('post', TOKEN_PATH).mutationOptions,
    mutationFn: async (params: TokenPayload): Promise<Schemas.JwtToken> => {
      if (!params.data.grant_type || !params.data.client_id) {
        throw new Error('grant_type and client_id are required')
      }

      return (await postUrlEncoded(TOKEN_PATH, {
        path: { realm_name: params.realm },
        body: {
          grant_type: params.data.grant_type,
          client_id: params.data.client_id,
          client_secret: params.data.client_secret,
          code: params.data.code,
          username: params.data.username,
          password: params.data.password,
          refresh_token: params.data.refresh_token,
          scope: params.data.scope,
          code_verifier: params.data.code_verifier,
          redirect_uri: params.data.redirect_uri,
        },
      })) as Schemas.JwtToken
    },
  })
}

export const useRegistrationMutation = () => {
  return useMutation({
    ...window.tanstackApi.mutation(
      'post',
      '/realms/{realm_name}/protocol/openid-connect/registrations'
    ).mutationOptions,
  })
}

export const useVerifyEmailMutation = () => {
  return useMutation({
    ...window.tanstackApi.mutation('post', VERIFY_EMAIL_PATH).mutationOptions,
  })
}

export interface RevokeTokenPayload {
  realm: string
  data: {
    token: string
    client_id: string
    token_type_hint?: string
  }
}

export const useRevokeTokenMutation = () => {
  return useMutation({
    //...window.tanstackApi.mutation('post', REVOKE_TOKEN_PATH).mutationOptions,
    mutationFn: async (params: RevokeTokenPayload): Promise<void> => {
      await postUrlEncoded(REVOKE_TOKEN_PATH, {
        path: { realm_name: params.realm },
        body: {
          token: params.data.token,
          client_id: params.data.client_id,
          token_type_hint: params.data.token_type_hint,
        },
      })
    },
  })
}

export interface LogoutPayload {
  realm: string
  data?: {
    id_token_hint?: string
    post_logout_redirect_uri?: string
    state?: string
    client_id?: string
  }
}

export const useLogoutMutation = () => {
  return useMutation({
    mutationFn: async (params: LogoutPayload): Promise<void> => {
      await postUrlEncoded(LOGOUT_PATH, {
        path: { realm_name: params.realm },
        body: {
          id_token_hint: params.data?.id_token_hint,
          post_logout_redirect_uri: params.data?.post_logout_redirect_uri,
          state: params.data?.state,
          client_id: params.data?.client_id,
        },
      })
    },
  })
}

export interface ResendVerificationEmailPayload {
  realm: string
}

export interface ResendVerificationEmailResponse {
  message: string
}

export const useResendVerificationEmailMutation = () => {
  return useMutation({
    mutationFn: async (params: ResendVerificationEmailPayload): Promise<ResendVerificationEmailResponse> => {
      const url = `${window.apiUrl}${RESEND_VERIFICATION_EMAIL_PATH.replace('{realm_name}', params.realm)}`

      const response = await fetch(url, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
        },
        credentials: 'include',
      })

      if (!response.ok) {
        let errorBody: Record<string, unknown> | undefined
        try {
          errorBody = await response.json()
        } catch {
          errorBody = undefined
        }

        const error: ApiRequestError = new Error(
          errorMessageFromBody(errorBody) ?? `HTTP ${response.status}: ${response.statusText}`
        )
        error.status = response.status
        error.data = errorBody
        throw error
      }

      return (await response.json()) as ResendVerificationEmailResponse
    },
  })
}
