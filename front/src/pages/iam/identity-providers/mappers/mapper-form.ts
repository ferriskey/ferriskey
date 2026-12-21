export type MapperSyncMode = 'import' | 'force'

export type MapperFieldKind =
  | 'claim_path'
  | 'string'
  | 'conditions'
  | 'role_id'
  | 'organization_id'
  | 'group_id'
  | 'property'

export interface MapperFieldDescriptor {
  name: string
  kind: MapperFieldKind
  required: boolean
}

export interface MapperTypeDescriptor {
  type: string
  display_name: string
  fields: MapperFieldDescriptor[]
}

export interface ConditionDraft {
  claim: string
  match: string
  value: string
}

export interface MapperDraft {
  name: string
  syncMode: MapperSyncMode
  type: string
  values: Record<string, string>
  conditions: ConditionDraft[]
}

export type MapperDraftErrors = Record<string, string>

export interface MapperRequestBody {
  name: string
  sync_mode: MapperSyncMode
  type: string
  config: Record<string, unknown>
}

export interface StoredMapper {
  name: string
  sync_mode: MapperSyncMode
  type: string
  config: unknown
}

export interface TargetNames {
  role: (id: string) => string | undefined
  group: (id: string) => string | undefined
}

const MAX_PATTERN_LEN = 1024
const MAX_ATTRIBUTE_LEN = 255
const DEFAULT_MATCH = 'equals'
const KEY_PREFIX = 'mappers.validation'

const blankCondition = (): ConditionDraft => ({ claim: '', match: DEFAULT_MATCH, value: '' })

export const emptyDraft = (): MapperDraft => ({
  name: '',
  syncMode: 'import',
  type: '',
  values: {},
  conditions: [blankCondition()],
})

export const switchType = (draft: MapperDraft, type: string): MapperDraft => ({
  ...emptyDraft(),
  name: draft.name,
  syncMode: draft.syncMode,
  type,
})

export const addCondition = (draft: MapperDraft): MapperDraft => ({
  ...draft,
  conditions: [...draft.conditions, blankCondition()],
})

export const removeCondition = (draft: MapperDraft, index: number): MapperDraft =>
  draft.conditions.length <= 1
    ? draft
    : { ...draft, conditions: draft.conditions.filter((_, position) => position !== index) }

export const updateCondition = (
  draft: MapperDraft,
  index: number,
  patch: Partial<ConditionDraft>
): MapperDraft => ({
  ...draft,
  conditions: draft.conditions.map((condition, position) =>
    position === index ? { ...condition, ...patch } : condition
  ),
})

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value)

const text = (value: unknown): string => (typeof value === 'string' ? value : '')

const conditionsFrom = (value: unknown): ConditionDraft[] => {
  if (!Array.isArray(value)) return []
  return value.filter(isRecord).map((entry) => ({
    claim: text(entry.claim),
    match: text(entry.match) || DEFAULT_MATCH,
    value: text(entry.value),
  }))
}

export const draftFromMapper = (mapper: StoredMapper): MapperDraft => {
  const config = isRecord(mapper.config) ? mapper.config : {}
  const values: Record<string, string> = {}
  for (const [key, value] of Object.entries(config)) {
    if (typeof value === 'string') values[key] = value
  }
  const conditions = conditionsFrom(config.conditions)
  return {
    name: mapper.name,
    syncMode: mapper.sync_mode,
    type: mapper.type,
    values,
    conditions: conditions.length > 0 ? conditions : [blankCondition()],
  }
}

export const buildMapperBody = (
  draft: MapperDraft,
  descriptor: MapperTypeDescriptor
): MapperRequestBody => {
  const config: Record<string, unknown> = {}
  for (const field of descriptor.fields) {
    config[field.name] =
      field.kind === 'conditions'
        ? draft.conditions.map(({ claim, match, value }) => ({
            claim: claim.trim(),
            match,
            value,
          }))
        : (draft.values[field.name] ?? '').trim()
  }
  return {
    name: draft.name.trim(),
    sync_mode: draft.syncMode,
    type: draft.type,
    config,
  }
}

export const isValidClaimPath = (path: string): boolean => {
  let current = 0
  const chars = [...path]
  for (let index = 0; index < chars.length; index += 1) {
    const char = chars[index]
    if (char === '\\') {
      if (index + 1 >= chars.length) return false
      index += 1
      current += 1
    } else if (char === '.') {
      if (current === 0) return false
      current = 0
    } else {
      current += 1
    }
  }
  return current > 0
}

const conditionsError = (conditions: ConditionDraft[]): string | undefined => {
  if (conditions.length === 0) return `${KEY_PREFIX}.conditions_required`
  for (const condition of conditions) {
    if (condition.claim.trim() === '' || (condition.match === 'regex' && condition.value === '')) {
      return `${KEY_PREFIX}.condition_incomplete`
    }
    if (!isValidClaimPath(condition.claim.trim())) return `${KEY_PREFIX}.claim_invalid`
    if (condition.match === 'regex' && new TextEncoder().encode(condition.value).length > MAX_PATTERN_LEN) {
      return `${KEY_PREFIX}.regex_too_long`
    }
  }
  return undefined
}

const fieldError = (field: MapperFieldDescriptor, raw: string): string | undefined => {
  const value = raw.trim()
  switch (field.kind) {
    case 'claim_path':
      if (value === '') return `${KEY_PREFIX}.claim_required`
      return isValidClaimPath(value) ? undefined : `${KEY_PREFIX}.claim_invalid`
    case 'string':
      if (value === '') return `${KEY_PREFIX}.attribute_required`
      return [...value].length > MAX_ATTRIBUTE_LEN
        ? `${KEY_PREFIX}.attribute_too_long`
        : undefined
    case 'role_id':
      return value === '' ? `${KEY_PREFIX}.role_required` : undefined
    case 'organization_id':
      return value === '' ? `${KEY_PREFIX}.organization_required` : undefined
    case 'group_id':
      return value === '' ? `${KEY_PREFIX}.group_required` : undefined
    case 'property':
      return value === '' ? `${KEY_PREFIX}.property_required` : undefined
    case 'conditions':
      return undefined
  }
}

export const validateMapperDraft = (
  draft: MapperDraft,
  descriptor: MapperTypeDescriptor | undefined
): MapperDraftErrors => {
  const errors: MapperDraftErrors = {}
  if (draft.name.trim() === '') errors.name = `${KEY_PREFIX}.name_required`
  if (draft.type === '' || !descriptor) {
    errors.type = `${KEY_PREFIX}.type_required`
    return errors
  }
  for (const field of descriptor.fields) {
    const error =
      field.kind === 'conditions'
        ? conditionsError(draft.conditions)
        : fieldError(field, draft.values[field.name] ?? '')
    if (error) errors[field.name] = error
  }
  return errors
}

export const targetSummary = (type: string, config: unknown, names: TargetNames): string => {
  if (!isRecord(config)) return ''
  switch (type) {
    case 'claim-to-role':
    case 'hardcoded-role': {
      const id = text(config.role_id)
      return names.role(id) ?? id
    }
    case 'claim-to-group': {
      const id = text(config.group_id)
      return names.group(id) ?? id
    }
    case 'claim-to-attribute':
      return text(config.attribute)
    case 'claim-to-property':
      return text(config.property)
    default:
      return ''
  }
}
