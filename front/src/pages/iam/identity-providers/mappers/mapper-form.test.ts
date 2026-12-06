import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import {
  addCondition,
  buildMapperBody,
  draftFromMapper,
  emptyDraft,
  removeCondition,
  switchType,
  targetSummary,
  validateMapperDraft,
  type MapperTypeDescriptor,
} from './mapper-form.ts'

const claimToRole: MapperTypeDescriptor = {
  type: 'claim-to-role',
  display_name: 'Claim to role',
  fields: [
    { name: 'conditions', kind: 'conditions', required: true },
    { name: 'role_id', kind: 'role_id', required: true },
  ],
}

const hardcodedRole: MapperTypeDescriptor = {
  type: 'hardcoded-role',
  display_name: 'Hardcoded role',
  fields: [{ name: 'role_id', kind: 'role_id', required: true }],
}

const claimToAttribute: MapperTypeDescriptor = {
  type: 'claim-to-attribute',
  display_name: 'Claim to user attribute',
  fields: [
    { name: 'claim', kind: 'claim_path', required: true },
    { name: 'attribute', kind: 'string', required: true },
  ],
}

const claimToGroup: MapperTypeDescriptor = {
  type: 'claim-to-group',
  display_name: 'Claim to group',
  fields: [
    { name: 'conditions', kind: 'conditions', required: true },
    { name: 'organization_id', kind: 'organization_id', required: true },
    { name: 'group_id', kind: 'group_id', required: true },
  ],
}

const claimToProperty: MapperTypeDescriptor = {
  type: 'claim-to-property',
  display_name: 'Claim to user property',
  fields: [
    { name: 'claim', kind: 'claim_path', required: true },
    { name: 'property', kind: 'property', required: true },
  ],
}

const ROLE = '0198a4f0-0000-7000-8000-000000000001'
const ORG = '0198a4f0-0000-7000-8000-000000000002'
const GROUP = '0198a4f0-0000-7000-8000-000000000003'

describe('emptyDraft', () => {
  it('defaults to import mode with one blank condition', () => {
    const draft = emptyDraft()
    assert.equal(draft.syncMode, 'import')
    assert.equal(draft.type, '')
    assert.equal(draft.conditions.length, 1)
    assert.deepEqual(draft.conditions[0], { claim: '', match: 'equals', value: '' })
  })
})

describe('buildMapperBody', () => {
  it('builds a claim-to-role wire config', () => {
    const draft = {
      ...emptyDraft(),
      name: ' admins ',
      type: 'claim-to-role',
      values: { role_id: ROLE },
      conditions: [{ claim: 'realm_access.roles', match: 'contains', value: 'admin' }],
    }
    assert.deepEqual(buildMapperBody(draft, claimToRole), {
      name: 'admins',
      sync_mode: 'import',
      type: 'claim-to-role',
      config: {
        conditions: [{ claim: 'realm_access.roles', match: 'contains', value: 'admin' }],
        role_id: ROLE,
      },
    })
  })

  it('builds a hardcoded-role config with force mode', () => {
    const draft = {
      ...emptyDraft(),
      name: 'everyone',
      syncMode: 'force' as const,
      type: 'hardcoded-role',
      values: { role_id: ROLE },
    }
    assert.deepEqual(buildMapperBody(draft, hardcodedRole), {
      name: 'everyone',
      sync_mode: 'force',
      type: 'hardcoded-role',
      config: { role_id: ROLE },
    })
  })

  it('builds attribute and property configs without conditions', () => {
    const attribute = {
      ...emptyDraft(),
      name: 'dept',
      type: 'claim-to-attribute',
      values: { claim: 'org\\.unit.name', attribute: 'department' },
    }
    assert.deepEqual(buildMapperBody(attribute, claimToAttribute).config, {
      claim: 'org\\.unit.name',
      attribute: 'department',
    })
    const property = {
      ...emptyDraft(),
      name: 'first',
      type: 'claim-to-property',
      values: { claim: 'given_name', property: 'firstname' },
    }
    assert.deepEqual(buildMapperBody(property, claimToProperty).config, {
      claim: 'given_name',
      property: 'firstname',
    })
  })

  it('builds a claim-to-group config', () => {
    const draft = {
      ...emptyDraft(),
      name: 'staff',
      type: 'claim-to-group',
      values: { organization_id: ORG, group_id: GROUP },
      conditions: [{ claim: 'groups', match: 'regex', value: 'staff-.*' }],
    }
    assert.deepEqual(buildMapperBody(draft, claimToGroup).config, {
      conditions: [{ claim: 'groups', match: 'regex', value: 'staff-.*' }],
      organization_id: ORG,
      group_id: GROUP,
    })
  })
})

describe('buildMapperBody trimming', () => {
  it('trims claim paths and string fields but not condition values', () => {
    const draft = {
      ...emptyDraft(),
      name: 'n',
      type: 'claim-to-role',
      values: { role_id: ` ${ROLE} ` },
      conditions: [{ claim: ' roles ', match: 'equals', value: ' a ' }],
    }
    assert.deepEqual(buildMapperBody(draft, claimToRole).config, {
      conditions: [{ claim: 'roles', match: 'equals', value: ' a ' }],
      role_id: ROLE,
    })
    const attribute = {
      ...emptyDraft(),
      name: 'n',
      type: 'claim-to-attribute',
      values: { claim: ' c ', attribute: ' dept ' },
    }
    assert.deepEqual(buildMapperBody(attribute, claimToAttribute).config, {
      claim: 'c',
      attribute: 'dept',
    })
  })
})

describe('draftFromMapper', () => {
  it('round-trips every wire config', () => {
    const cases: Array<[MapperTypeDescriptor, Record<string, unknown>]> = [
      [
        claimToRole,
        {
          conditions: [{ claim: 'roles', match: 'equals', value: 'a' }],
          role_id: ROLE,
        },
      ],
      [hardcodedRole, { role_id: ROLE }],
      [claimToAttribute, { claim: 'a.b', attribute: 'x' }],
      [
        claimToGroup,
        {
          conditions: [{ claim: 'g', match: 'contains', value: 'v' }],
          organization_id: ORG,
          group_id: GROUP,
        },
      ],
      [claimToProperty, { claim: 'family_name', property: 'lastname' }],
    ]
    for (const [descriptor, config] of cases) {
      const draft = draftFromMapper({
        name: 'm',
        sync_mode: 'force',
        type: descriptor.type,
        config,
      })
      assert.equal(draft.syncMode, 'force')
      assert.deepEqual(buildMapperBody(draft, descriptor).config, config)
    }
  })

  it('keeps a blank condition when the stored config has none', () => {
    const draft = draftFromMapper({
      name: 'm',
      sync_mode: 'import',
      type: 'hardcoded-role',
      config: { role_id: ROLE },
    })
    assert.equal(draft.conditions.length, 1)
  })

  it('tolerates a malformed config', () => {
    const draft = draftFromMapper({
      name: 'm',
      sync_mode: 'import',
      type: 'claim-to-role',
      config: null,
    })
    assert.equal(draft.values.role_id ?? '', '')
    assert.equal(draft.conditions.length, 1)
  })
})

describe('conditions editing', () => {
  it('adds a blank row and removes by index but never the last row', () => {
    let draft = emptyDraft()
    draft = addCondition(draft)
    assert.equal(draft.conditions.length, 2)
    draft = removeCondition(draft, 0)
    assert.equal(draft.conditions.length, 1)
    draft = removeCondition(draft, 0)
    assert.equal(draft.conditions.length, 1)
  })
})

describe('switchType', () => {
  it('keeps name and mode but drops values of the previous type', () => {
    const draft = {
      ...emptyDraft(),
      name: 'keep',
      syncMode: 'force' as const,
      type: 'hardcoded-role',
      values: { role_id: ROLE },
    }
    const next = switchType(draft, 'claim-to-attribute')
    assert.equal(next.name, 'keep')
    assert.equal(next.syncMode, 'force')
    assert.equal(next.type, 'claim-to-attribute')
    assert.deepEqual(next.values, {})
  })
})

describe('validateMapperDraft', () => {
  const base = {
    ...emptyDraft(),
    name: 'ok',
    type: 'claim-to-role',
    values: { role_id: ROLE },
    conditions: [{ claim: 'roles', match: 'equals', value: 'a' }],
  }

  it('accepts a complete draft', () => {
    assert.deepEqual(validateMapperDraft(base, claimToRole), {})
  })

  it('requires name and type', () => {
    const errors = validateMapperDraft({ ...base, name: '  ', type: '' }, undefined)
    assert.equal(errors.name, 'mappers.validation.name_required')
    assert.equal(errors.type, 'mappers.validation.type_required')
  })

  it('requires a role', () => {
    const errors = validateMapperDraft({ ...base, values: {} }, claimToRole)
    assert.equal(errors.role_id, 'mappers.validation.role_required')
  })

  it('requires organization then group', () => {
    const errors = validateMapperDraft({ ...base, values: {} }, claimToGroup)
    assert.equal(errors.organization_id, 'mappers.validation.organization_required')
    assert.equal(errors.group_id, 'mappers.validation.group_required')
  })

  it('rejects an incomplete condition row', () => {
    const errors = validateMapperDraft(
      { ...base, conditions: [{ claim: '', match: 'equals', value: 'a' }] },
      claimToRole
    )
    assert.equal(errors.conditions, 'mappers.validation.condition_incomplete')
  })

  it('rejects a regex longer than 1024 bytes', () => {
    const errors = validateMapperDraft(
      { ...base, conditions: [{ claim: 'c', match: 'regex', value: 'a'.repeat(1025) }] },
      claimToRole
    )
    assert.equal(errors.conditions, 'mappers.validation.regex_too_long')
  })

  it('measures the regex length in UTF-8 bytes', () => {
    const within = validateMapperDraft(
      { ...base, conditions: [{ claim: 'c', match: 'regex', value: 'a'.repeat(1024) }] },
      claimToRole
    )
    assert.equal(within.conditions, undefined)
    const over = validateMapperDraft(
      { ...base, conditions: [{ claim: 'c', match: 'regex', value: 'é'.repeat(513) }] },
      claimToRole
    )
    assert.equal(over.conditions, 'mappers.validation.regex_too_long')
  })

  it('accepts an empty value for equals and contains but not for regex', () => {
    for (const match of ['equals', 'contains']) {
      const errors = validateMapperDraft(
        { ...base, conditions: [{ claim: 'c', match, value: '' }] },
        claimToRole
      )
      assert.equal(errors.conditions, undefined)
    }
    const errors = validateMapperDraft(
      { ...base, conditions: [{ claim: 'c', match: 'regex', value: '' }] },
      claimToRole
    )
    assert.equal(errors.conditions, 'mappers.validation.condition_incomplete')
  })

  it('rejects malformed claim paths', () => {
    const draft = { ...base, type: 'claim-to-property', values: { property: 'firstname' } }
    for (const claim of ['', 'a..b', '.a', 'a.', 'a\\']) {
      const errors = validateMapperDraft(
        { ...draft, values: { ...draft.values, claim } },
        claimToProperty
      )
      assert.equal(
        errors.claim,
        claim === '' ? 'mappers.validation.claim_required' : 'mappers.validation.claim_invalid',
        claim
      )
    }
  })

  it('accepts escaped dots in claim paths', () => {
    const errors = validateMapperDraft(
      {
        ...base,
        type: 'claim-to-property',
        values: { claim: 'a\\.b.c', property: 'firstname' },
      },
      claimToProperty
    )
    assert.deepEqual(errors, {})
  })

  it('bounds the attribute name to 255 characters', () => {
    const draft = {
      ...base,
      type: 'claim-to-attribute',
      values: { claim: 'a', attribute: 'x'.repeat(256) },
    }
    assert.equal(
      validateMapperDraft(draft, claimToAttribute).attribute,
      'mappers.validation.attribute_too_long'
    )
    assert.equal(
      validateMapperDraft({ ...draft, values: { claim: 'a', attribute: '' } }, claimToAttribute)
        .attribute,
      'mappers.validation.attribute_required'
    )
  })

  it('requires a property', () => {
    const errors = validateMapperDraft(
      { ...base, type: 'claim-to-property', values: { claim: 'a' } },
      claimToProperty
    )
    assert.equal(errors.property, 'mappers.validation.property_required')
  })
})

describe('targetSummary', () => {
  const names = {
    role: (id: string) => (id === ROLE ? 'admin' : undefined),
    group: (id: string) => (id === GROUP ? 'staff' : undefined),
  }

  it('names the role', () => {
    assert.equal(targetSummary('claim-to-role', { role_id: ROLE }, names), 'admin')
    assert.equal(targetSummary('hardcoded-role', { role_id: ROLE }, names), 'admin')
  })

  it('falls back to the id while a name is unknown', () => {
    assert.equal(targetSummary('hardcoded-role', { role_id: 'zzz' }, names), 'zzz')
  })

  it('names the group, the attribute key and the property', () => {
    assert.equal(
      targetSummary('claim-to-group', { organization_id: ORG, group_id: GROUP }, names),
      'staff'
    )
    assert.equal(
      targetSummary('claim-to-attribute', { claim: 'a', attribute: 'department' }, names),
      'department'
    )
    assert.equal(
      targetSummary('claim-to-property', { claim: 'a', property: 'lastname' }, names),
      'lastname'
    )
  })

  it('returns an empty string for an unknown type or config', () => {
    assert.equal(targetSummary('mystery', {}, names), '')
    assert.equal(targetSummary('hardcoded-role', null, names), '')
  })
})
