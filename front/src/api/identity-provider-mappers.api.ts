import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'

interface ProviderQuery {
  realm: string
  alias: string
}

const MAPPER_TYPES_STALE_MS = 5 * 60 * 1000

export const identityProviderMappersKey = (realm: string, alias: string) =>
  window.tanstackApi.get('/realms/{realm_name}/identity-providers/{alias}/mappers', {
    path: { realm_name: realm, alias },
  }).queryKey

const identityProviderMapperKey = (realm: string, alias: string, mapperId: string) =>
  window.tanstackApi.get('/realms/{realm_name}/identity-providers/{alias}/mappers/{mapper_id}', {
    path: { realm_name: realm, alias, mapper_id: mapperId },
  }).queryKey

export const useIdentityProviderMappers = ({ realm, alias }: ProviderQuery) =>
  useQuery({
    ...window.tanstackApi.get('/realms/{realm_name}/identity-providers/{alias}/mappers', {
      path: { realm_name: realm, alias },
    }).queryOptions,
    enabled: !!realm && !!alias,
  })

export const useIdentityProviderMapper = ({
  realm,
  alias,
  mapperId,
}: ProviderQuery & { mapperId?: string }) =>
  useQuery({
    ...window.tanstackApi.get('/realms/{realm_name}/identity-providers/{alias}/mappers/{mapper_id}', {
      path: { realm_name: realm, alias, mapper_id: mapperId ?? '' },
    }).queryOptions,
    enabled: !!realm && !!alias && !!mapperId,
  })

export const useIdentityProviderMapperTypes = ({ realm }: { realm: string }) =>
  useQuery({
    ...window.tanstackApi.get('/realms/{realm_name}/identity-provider-mapper-types', {
      path: { realm_name: realm },
    }).queryOptions,
    staleTime: MAPPER_TYPES_STALE_MS,
    enabled: !!realm,
  })

export const useCreateIdentityProviderMapper = () => {
  const queryClient = useQueryClient()

  return useMutation({
    ...window.tanstackApi.mutation('post', '/realms/{realm_name}/identity-providers/{alias}/mappers')
      .mutationOptions,
    onSuccess: async (_, variables) => {
      await queryClient.invalidateQueries({
        queryKey: identityProviderMappersKey(variables.path.realm_name, variables.path.alias),
      })
    },
  })
}

export const useUpdateIdentityProviderMapper = () => {
  const queryClient = useQueryClient()

  return useMutation({
    ...window.tanstackApi.mutation(
      'put',
      '/realms/{realm_name}/identity-providers/{alias}/mappers/{mapper_id}'
    ).mutationOptions,
    onSuccess: async (_, variables) => {
      const { realm_name, alias, mapper_id } = variables.path
      await queryClient.invalidateQueries({
        queryKey: identityProviderMappersKey(realm_name, alias),
      })
      await queryClient.invalidateQueries({
        queryKey: identityProviderMapperKey(realm_name, alias, mapper_id),
      })
    },
  })
}

export const useDeleteIdentityProviderMapper = () => {
  const queryClient = useQueryClient()

  return useMutation({
    ...window.tanstackApi.mutation(
      'delete',
      '/realms/{realm_name}/identity-providers/{alias}/mappers/{mapper_id}'
    ).mutationOptions,
    onSuccess: async (_, variables) => {
      const { realm_name, alias, mapper_id } = variables.path
      await queryClient.invalidateQueries({
        queryKey: identityProviderMappersKey(realm_name, alias),
      })
      queryClient.removeQueries({
        queryKey: identityProviderMapperKey(realm_name, alias, mapper_id),
      })
    },
  })
}
