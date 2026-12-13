import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type { Schemas } from './api.client'

export type TrustAnchor = Schemas.TrustAnchorResponse

const trustAnchorsKey = (realm: string) =>
  window.tanstackApi.get('/realms/{realm_name}/trust-anchors', {
    path: { realm_name: realm },
  }).queryKey

export const useGetTrustAnchors = ({ realm }: { realm?: string }) => {
  return useQuery({
    ...window.tanstackApi.get('/realms/{realm_name}/trust-anchors', {
      path: { realm_name: realm ?? '' },
    }).queryOptions,
    enabled: !!realm,
  })
}

export const useGetAdvertisedAuthentication = ({ realm }: { realm?: string }) => {
  return useQuery({
    ...window.tanstackApi.get('/realms/{realm_name}/.well-known/openid-configuration', {
      path: { realm_name: realm ?? '' },
    }).queryOptions,
    enabled: !!realm,
  })
}

export const useCreateTrustAnchor = () => {
  const queryClient = useQueryClient()

  return useMutation({
    mutationFn: ({ realm, body }: { realm: string; body: Schemas.CreateTrustAnchorValidator }) =>
      window.api.post('/realms/{realm_name}/trust-anchors', {
        path: { realm_name: realm },
        body,
      }),
    onSuccess: async (_response, variables) => {
      await queryClient.invalidateQueries({ queryKey: trustAnchorsKey(variables.realm) })
    },
  })
}

export const useUpdateTrustAnchor = () => {
  const queryClient = useQueryClient()

  return useMutation({
    mutationFn: ({
      realm,
      id,
      body,
    }: {
      realm: string
      id: string
      body: Schemas.UpdateTrustAnchorValidator
    }) =>
      window.api.put('/realms/{realm_name}/trust-anchors/{id}', {
        path: { realm_name: realm, id },
        body,
      }),
    onSuccess: async (_response, variables) => {
      await queryClient.invalidateQueries({ queryKey: trustAnchorsKey(variables.realm) })
    },
  })
}

export const useDeleteTrustAnchor = () => {
  const queryClient = useQueryClient()

  return useMutation({
    mutationFn: ({ realm, id }: { realm: string; id: string }) =>
      window.api.delete('/realms/{realm_name}/trust-anchors/{id}', {
        path: { realm_name: realm, id },
      }),
    onSuccess: async (_response, variables) => {
      await queryClient.invalidateQueries({ queryKey: trustAnchorsKey(variables.realm) })
    },
  })
}
