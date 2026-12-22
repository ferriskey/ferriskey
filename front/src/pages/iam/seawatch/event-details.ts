export const asRecord = (details: unknown): Record<string, unknown> | null =>
  typeof details === 'object' && details !== null && !Array.isArray(details)
    ? (details as Record<string, unknown>)
    : null

const detailValue = (value: unknown) =>
  typeof value === 'object' && value !== null ? JSON.stringify(value) : String(value)

export const detailSummary = (details: unknown) => {
  const record = asRecord(details)
  if (!record) return null
  const entries = Object.entries(record).filter(
    ([key]) => key !== 'reason' && key !== 'error_code'
  )
  if (entries.length === 0) return null
  return entries.map(([key, value]) => `${key}=${detailValue(value)}`).join(' · ')
}
