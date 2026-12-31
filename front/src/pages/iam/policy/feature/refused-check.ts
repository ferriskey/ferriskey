import { apiErrorMessage, apiErrorPayload } from '@/lib/api-error'
import { cedarIssueOf } from '../cedar-issue'
import type { CedarCheck } from '../ui/cedar-editor'

/** The editor state after the server refused a save. */
export const refusedCheck = (error: unknown, subject?: string): CedarCheck => ({
  status: 'invalid',
  issue: cedarIssueOf(apiErrorPayload(error)?.errors, subject) ?? { message: apiErrorMessage(error) },
})
