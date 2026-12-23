import assert from 'node:assert/strict'
import { realpathSync } from 'node:fs'
import { createRequire } from 'node:module'
import { test } from 'node:test'

const fromApp = createRequire(import.meta.url)
const fromPackage = (name: string) => createRequire(realpathSync(fromApp.resolve(name)))

test('the app and react-router-dom share one copy of react-router', () => {
  assert.equal(
    realpathSync(fromPackage('react-router-dom').resolve('react-router')),
    realpathSync(fromApp.resolve('react-router')),
  )
})

test('mjml-browser finds the cheerio it requires', () => {
  assert.doesNotThrow(() => fromPackage('mjml-browser').resolve('cheerio'))
})
