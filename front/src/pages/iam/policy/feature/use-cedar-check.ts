import { useEffect } from 'react'
import { useValidatePolicies } from '@/api/policy.api'
import { parseCedarMessage } from '../cedar-issue'
import { isBodyFilled, type PolicyBody } from '../policy-body'
import type { CedarCheck } from '../ui/cedar-editor'
import { refusedCheck } from './refused-check'

const TYPING_PAUSE_MS = 400
const CANDIDATE_NAME = 'draft'

/** Asks the server to check a policy each time the typing pauses. */
export function useCedarCheck(realm: string, body: PolicyBody): CedarCheck {
  const { mutate, data, error, variables } = useValidatePolicies()
  const filled = isBodyFilled(body)
  const candidate = JSON.stringify(body)

  useEffect(() => {
    if (!filled) return
    const timer = setTimeout(() => {
      mutate({
        path: { realm_name: realm },
        body: { policies: [{ name: CANDIDATE_NAME, body: JSON.parse(candidate) as PolicyBody }] },
      })
    }, TYPING_PAUSE_MS)
    return () => clearTimeout(timer)
  }, [mutate, realm, candidate, filled])

  if (!filled) return { status: 'idle' }
  if (JSON.stringify(variables?.body.policies[0]?.body) !== candidate) return { status: 'checking' }
  if (error) return refusedCheck(error)
  if (!data) return { status: 'checking' }
  if (data.valid || data.issues.length === 0) return { status: 'valid' }
  const [issue] = data.issues
  return { status: 'invalid', issue: { ...issue, ...parseCedarMessage(issue.message) } }
}
