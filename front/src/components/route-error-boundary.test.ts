import test from 'node:test'
import assert from 'node:assert/strict'

import { RouteErrorBoundary } from './route-error-boundary.ts'

function boundaryAt(route: string) {
  const boundary = new RouteErrorBoundary({ resetKey: route, fallback: 'fallback', children: 'page' })

  const moveTo = (nextRoute: string) => {
    const derived = RouteErrorBoundary.getDerivedStateFromProps(
      { ...boundary.props, resetKey: nextRoute },
      boundary.state
    )
    boundary.state = { ...boundary.state, ...derived }
  }

  const failToRender = () => {
    boundary.state = { ...boundary.state, ...RouteErrorBoundary.getDerivedStateFromError() }
  }

  return { boundary, moveTo, failToRender }
}

test('a page that renders is shown', () => {
  const { boundary } = boundaryAt('/users')

  assert.equal(boundary.render(), 'page')
})

test('a page that fails to render is replaced by the fallback', () => {
  const { boundary, failToRender } = boundaryAt('/users')

  failToRender()

  assert.equal(boundary.render(), 'fallback')
})

test('the fallback stays while the route does not change', () => {
  const { boundary, moveTo, failToRender } = boundaryAt('/users')
  failToRender()

  moveTo('/users')

  assert.equal(boundary.render(), 'fallback')
})

test('moving to another route shows the page again', () => {
  const { boundary, moveTo, failToRender } = boundaryAt('/users')
  failToRender()

  moveTo('/roles')

  assert.equal(boundary.render(), 'page')
})

test('a page that fails on the new route is replaced by the fallback again', () => {
  const { boundary, moveTo, failToRender } = boundaryAt('/users')
  failToRender()
  moveTo('/roles')

  failToRender()
  moveTo('/roles')

  assert.equal(boundary.render(), 'fallback')
})
