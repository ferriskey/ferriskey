import assert from 'node:assert/strict'
import { realpathSync } from 'node:fs'
import { createRequire } from 'node:module'
import { test } from 'node:test'
import { pathToFileURL } from 'node:url'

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

test('mjml-browser renders a template that goes through the cheerio selectors', async () => {
  const mjml2html = fromApp('mjml-browser')
  const template = `<mjml>
    <mj-head><mj-style inline="inline">.note a:first-child { color: #123456 }</mj-style></mj-head>
    <mj-body><mj-section><mj-column>
      <mj-text css-class="note"><a href="https://example.com">link</a></mj-text>
    </mj-column></mj-section></mj-body>
  </mjml>`

  const { html } = await mjml2html(template, { validationLevel: 'soft' })

  assert.match(html, /<a href="https:\/\/example\.com" style="color: #123456;?">link<\/a>/)
})

test('the ES module build of cheerio selects elements', async () => {
  const cheerioPath = fromPackage('mjml-browser').resolve('cheerio')
  const esmPath = cheerioPath.replace('/dist/commonjs/', '/dist/esm/')
  const { load } = await import(pathToFileURL(esmPath).href)
  const $ = load('<ul><li>first</li><li><b>second</b></li></ul>')

  const selected = $('ul > li:has(b)').text()

  assert.equal(selected, 'second')
})
