import type { Schemas } from '@/api/api.client'
import type { PolicyEffect } from './policy-effect.ts'

export type PolicyFilter = 'all' | 'permit' | 'forbid' | 'disabled'

interface FilterableRow {
  policy: Pick<Schemas.PolicyResponse, 'name' | 'description' | 'enabled'>
  effect: PolicyEffect | undefined
}

const FILTERS: Record<PolicyFilter, (row: FilterableRow) => boolean> = {
  all: () => true,
  permit: (row) => row.effect === 'permit',
  forbid: (row) => row.effect === 'forbid',
  disabled: (row) => !row.policy.enabled,
}

export function filterPolicies<T extends FilterableRow>(
  rows: readonly T[],
  filter: PolicyFilter,
  search: string
): T[] {
  const needle = search.trim().toLowerCase()
  return rows.filter(
    (row) =>
      FILTERS[filter](row) &&
      `${row.policy.name}\n${row.policy.description ?? ''}`.toLowerCase().includes(needle)
  )
}

export function countPolicies(rows: readonly FilterableRow[]): Record<PolicyFilter, number> {
  const count = (filter: PolicyFilter) => rows.filter(FILTERS[filter]).length
  return {
    all: count('all'),
    permit: count('permit'),
    forbid: count('forbid'),
    disabled: count('disabled'),
  }
}
