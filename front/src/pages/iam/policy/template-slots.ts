import type { Schemas } from '@/api/api.client'

export const TEMPLATE_SLOTS = ['?principal', '?resource'] as const

export type TemplateSlot = (typeof TEMPLATE_SLOTS)[number]

const COMMENT_OR_STRING = /\/\/[^\n]*|"(?:[^"\\]|\\.)*"/g

/** The blanks a policy template leaves to the policies made from it. */
export function slotsOf(source: string): TemplateSlot[] {
  const code = source.replace(COMMENT_OR_STRING, '')
  return TEMPLATE_SLOTS.filter((slot) => code.includes(slot))
}

export const countPoliciesOf = (
  templateId: string,
  policies: readonly Pick<Schemas.PolicyResponse, 'body'>[]
) =>
  policies.filter(({ body }) => body.type === 'linked' && body.template_id === templateId).length
