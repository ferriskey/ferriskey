import assert from 'node:assert/strict'
import { test } from 'node:test'
import { actionsOf, entityTypesOf } from './schema-names.ts'

const SCHEMA = `namespace Shop {
  // action hidden
  entity Order, Invoice { owner: FerrisKey::User };
  action read, "send back" appliesTo { principal: [FerrisKey::User], resource: [Order] };
  action refund in read;
}`

test('reads the actions of a schema', () => {
  assert.deepEqual(actionsOf(SCHEMA), ['read', 'send back', 'refund'])
})

test('reads the entity types of a schema', () => {
  assert.deepEqual(entityTypesOf('Shop', SCHEMA), ['Shop::Order', 'Shop::Invoice'])
})
