import type { RelationOption, RelationSource } from '@/components/kit'
import type { Schemas } from '@/api/api.client'
import { GROUP_SEARCH_LIMIT, useGroup, useGroups, type Group } from '@/api/group.api'
import {
  ORGANIZATION_SEARCH_LIMIT,
  useGetOrganization,
  useGetOrganizations,
} from '@/api/organization.api'
import { ROLE_SEARCH_LIMIT, useGetRole, useGetRoles } from '@/api/role.api'

const roleLabel = (role: Schemas.Role) =>
  role.client?.client_id ? `${role.client.client_id}.${role.name}` : role.name

const toRoleOption = (role: Schemas.Role): RelationOption => ({
  id: role.id,
  label: roleLabel(role),
  sublabel: role.description ?? undefined,
})

const toOrganizationOption = (organization: Schemas.Organization): RelationOption => ({
  id: organization.id,
  label: organization.name,
  sublabel: organization.alias,
})

const toGroupOption = (group: Group): RelationOption => ({
  id: group.id,
  label: group.name,
  sublabel: group.description ?? undefined,
})

export const roleOptionLabel = roleLabel

export const roleSource = (realm: string): RelationSource => ({
  useOptions: (search) => {
    const { data, isLoading } = useGetRoles({
      realm,
      query: {
        search: search.trim() || undefined,
        order_by: 'name',
        order: 'asc',
        limit: ROLE_SEARCH_LIMIT,
      },
    })
    return { options: (data?.data ?? []).map(toRoleOption), loading: isLoading }
  },
  useSelected: (id) => {
    const { data } = useGetRole({ realm, roleId: id })
    return data?.data ? toRoleOption(data.data) : undefined
  },
})

export const organizationSource = (realm: string): RelationSource => ({
  useOptions: (search) => {
    const { data, isLoading } = useGetOrganizations({
      realm,
      query: {
        search: search.trim() || undefined,
        order_by: 'name',
        order: 'asc',
        limit: ORGANIZATION_SEARCH_LIMIT,
      },
    })
    return { options: (data?.data ?? []).map(toOrganizationOption), loading: isLoading }
  },
  useSelected: (id) => {
    const { data } = useGetOrganization({ realm, organizationId: id })
    return data ? toOrganizationOption(data) : undefined
  },
})

export const groupSource = (realm: string, organizationId: string): RelationSource => ({
  useOptions: (search) => {
    const { data, isLoading } = useGroups({
      realm,
      orgId: organizationId || undefined,
      query: {
        search: search.trim() || undefined,
        order_by: 'name',
        order: 'asc',
        limit: GROUP_SEARCH_LIMIT,
      },
    })
    return { options: (data?.data ?? []).map(toGroupOption), loading: isLoading }
  },
  useSelected: (id) => {
    const { data } = useGroup({ realm, orgId: organizationId || undefined, groupId: id })
    return data ? toGroupOption(data) : undefined
  },
})
