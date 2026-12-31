import { useEffect } from 'react'
import { useValidatePolicies } from '@/api/policy.api'
import { apiErrorMessage } from '@/lib/api-error'
import type { CedarCheck } from '../ui/cedar-editor'

const TYPING_PAUSE_MS = 400
const CANDIDATE_NAME = 'draft'

/** Asks the server to check a policy each time the typing pauses. */
export function useCedarCheck(realm: string, source: string | undefined): CedarCheck {
  const { mutate, data, error, variables } = useValidatePolicies()
  const blank = !source?.trim()

  useEffect(() => {
    if (blank || source === undefined) return
    const timer = setTimeout(() => {
      mutate({
        path: { realm_name: realm },
        body: { policies: [{ name: CANDIDATE_NAME, body: { type: 'static', source } }] },
      })
    }, TYPING_PAUSE_MS)
    return () => clearTimeout(timer)
  }, [mutate, realm, source, blank])

  if (blank) return { status: 'idle' }

  const checked = variables?.body.policies[0]?.body
  if (checked?.type !== 'static' || checked.source !== source) return { status: 'checking' }
  if (error) return { status: 'invalid', issue: { message: apiErrorMessage(error) } }
  if (!data) return { status: 'checking' }
  if (data.valid || data.issues.length === 0) return { status: 'valid' }
  return { status: 'invalid', issue: data.issues[0] }
}
