import type { Schemas } from '@/api/api.client'

const POSITION = /^(\d+):(\d+): /
const POLICY_REFERENCE = /^for policy `[^`]*`, /

/**
 * Reads what the compiler says, such as "2:17: unexpected end of input". The policy it names is
 * left out: it is the one on the page, under an identifier made for the check.
 */
export function parseCedarMessage(text: string): Schemas.IssueBody {
  const position = POSITION.exec(text)
  const message = text.replace(POSITION, '').replace(POLICY_REFERENCE, '')
  if (!position) return { message }
  return { message, line: Number(position[1]), column: Number(position[2]) }
}

/** The first compiler message of a refused save. The generic text of the error code hides it. */
export function cedarIssueOf(errors: unknown): Schemas.IssueBody | undefined {
  if (!Array.isArray(errors)) return undefined
  const first = errors.find(
    (entry): entry is Schemas.IssueBody => typeof entry?.message === 'string'
  )
  return first && parseCedarMessage(first.message)
}
