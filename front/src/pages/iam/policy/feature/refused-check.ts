import { apiErrorMessage, apiErrorPayload } from '@/lib/api-error'
import { cedarIssueOf } from '../cedar-issue'
import type { CedarCheck } from '../ui/cedar-editor'

/** The editor state after the server refused a save. */
export const refusedCheck = (error: unknown): CedarCheck => ({
  status: 'invalid',
  issue: cedarIssueOf(apiErrorPayload(error)?.errors) ?? { message: apiErrorMessage(error) },
})
