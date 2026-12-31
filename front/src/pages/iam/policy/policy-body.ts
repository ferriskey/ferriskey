import type { Schemas } from '@/api/api.client'
import { slotsOf } from './template-slots.ts'

export type PolicyBody = Schemas.PolicyBodyBody
export type PolicyLinks = Record<string, Schemas.EntityRefBody>

export const NO_ENTITY: Schemas.EntityRefBody = { type: '', id: '' }

/** One link per blank of the template, empty when it is not filled in yet. */
export function linksFor(template: Schemas.TemplateResponse, links: PolicyLinks = {}): PolicyLinks {
  return Object.fromEntries(slotsOf(template.source).map((slot) => [slot, links[slot] ?? NO_ENTITY]))
}

/** Whether a policy has everything the server needs to check it. */
export function isBodyFilled(body: PolicyBody): boolean {
  if (body.type === 'static') return body.source.trim() !== ''
  const links = Object.values(body.links)
  return links.length > 0 && links.every((entity) => entity.type.trim() && entity.id.trim())
}
