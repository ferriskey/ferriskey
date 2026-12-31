import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type { BaseQuery } from '.'
import { invalidateEndpoint } from './api.tanstack'

export const useGetPolicyState = ({ realm = 'master' }: BaseQuery) =>
  useQuery(
    window.tanstackApi.get('/realms/{realm_name}/authz/state', {
      path: { realm_name: realm },
    }).queryOptions
  )

export const useSetPolicyState = () => {
  const queryClient = useQueryClient()
  return useMutation({
    ...window.tanstackApi.mutation('put', '/realms/{realm_name}/authz/state').mutationOptions,
    onSuccess: () => invalidateEndpoint(queryClient, '/realms/{realm_name}/authz/state'),
  })
}

export const useGetPolicies = ({ realm = 'master' }: BaseQuery) =>
  useQuery(
    window.tanstackApi.get('/realms/{realm_name}/authz/policies', {
      path: { realm_name: realm },
      query: {},
    }).queryOptions
  )

export const useGetPolicy = ({ realm = 'master', policyId }: BaseQuery & { policyId: string }) =>
  useQuery(
    window.tanstackApi.get('/realms/{realm_name}/authz/policies/{policy_id}', {
      path: { realm_name: realm, policy_id: policyId },
      query: {},
    }).queryOptions
  )

const usePolicyInvalidation = () => {
  const queryClient = useQueryClient()
  return () =>
    Promise.all([
      invalidateEndpoint(queryClient, '/realms/{realm_name}/authz/policies'),
      invalidateEndpoint(queryClient, '/realms/{realm_name}/authz/policies/{policy_id}'),
    ])
}

export const useCreatePolicy = () => {
  const invalidate = usePolicyInvalidation()
  return useMutation({
    ...window.tanstackApi.mutation('post', '/realms/{realm_name}/authz/policies').mutationOptions,
    onSuccess: invalidate,
  })
}

export const useUpdatePolicy = () => {
  const invalidate = usePolicyInvalidation()
  return useMutation({
    ...window.tanstackApi.mutation('put', '/realms/{realm_name}/authz/policies/{policy_id}')
      .mutationOptions,
    onSuccess: invalidate,
  })
}

export const useDeletePolicy = () => {
  const queryClient = useQueryClient()
  return useMutation({
    ...window.tanstackApi.mutation('delete', '/realms/{realm_name}/authz/policies/{policy_id}')
      .mutationOptions,
    onSuccess: () => invalidateEndpoint(queryClient, '/realms/{realm_name}/authz/policies'),
  })
}

export const useValidatePolicies = () =>
  useMutation(
    window.tanstackApi.mutation('post', '/realms/{realm_name}/authz/policies/validate')
      .mutationOptions
  )

export const useGetPolicyTemplates = ({ realm = 'master' }: BaseQuery) =>
  useQuery(
    window.tanstackApi.get('/realms/{realm_name}/authz/templates', {
      path: { realm_name: realm },
    }).queryOptions
  )

export const useGetPolicyTemplate = ({
  realm = 'master',
  templateId,
}: BaseQuery & { templateId: string | undefined }) =>
  useQuery({
    ...window.tanstackApi.get('/realms/{realm_name}/authz/templates/{template_id}', {
      path: { realm_name: realm, template_id: templateId ?? '' },
    }).queryOptions,
    enabled: !!templateId,
  })

export const useCreatePolicyTemplate = () => {
  const queryClient = useQueryClient()
  return useMutation({
    ...window.tanstackApi.mutation('post', '/realms/{realm_name}/authz/templates').mutationOptions,
    onSuccess: () => invalidateEndpoint(queryClient, '/realms/{realm_name}/authz/templates'),
  })
}

export const useUpdatePolicyTemplate = () => {
  const queryClient = useQueryClient()
  return useMutation({
    ...window.tanstackApi.mutation('put', '/realms/{realm_name}/authz/templates/{template_id}')
      .mutationOptions,
    onSuccess: () =>
      Promise.all([
        invalidateEndpoint(queryClient, '/realms/{realm_name}/authz/templates'),
        invalidateEndpoint(queryClient, '/realms/{realm_name}/authz/templates/{template_id}'),
      ]),
  })
}

export const useDeletePolicyTemplate = () => {
  const queryClient = useQueryClient()
  return useMutation({
    ...window.tanstackApi.mutation('delete', '/realms/{realm_name}/authz/templates/{template_id}')
      .mutationOptions,
    onSuccess: () => invalidateEndpoint(queryClient, '/realms/{realm_name}/authz/templates'),
  })
}

const NOT_FOUND = 404

/** `null` when the realm has not written a schema yet. */
export const useGetPolicySchema = ({ realm = 'master' }: BaseQuery) => {
  const query = useQuery({
    ...window.tanstackApi.get('/realms/{realm_name}/authz/schema', {
      path: { realm_name: realm },
    }).queryOptions,
    retry: false,
  })
  const missing = (query.error as { status?: number } | null)?.status === NOT_FOUND
  return {
    schema: missing ? null : query.data,
    isLoading: query.isLoading,
    error: missing ? null : query.error,
  }
}

export const useGetBuiltinPolicySchema = ({ realm = 'master' }: BaseQuery) =>
  useQuery(
    window.tanstackApi.get('/realms/{realm_name}/authz/schema/builtin', {
      path: { realm_name: realm },
    }).queryOptions
  )

export const useReplacePolicySchema = () => {
  const queryClient = useQueryClient()
  return useMutation({
    ...window.tanstackApi.mutation('put', '/realms/{realm_name}/authz/schema').mutationOptions,
    onSuccess: () => invalidateEndpoint(queryClient, '/realms/{realm_name}/authz/schema'),
  })
}

export const useSimulatePolicies = () =>
  useMutation(
    window.tanstackApi.mutation('post', '/realms/{realm_name}/authz/simulate').mutationOptions
  )
