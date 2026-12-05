import { test } from 'node:test'
import assert from 'node:assert/strict'
import { checkTarget, describeTarget, locatorFor } from '../src/locator.js'

// A page that records which locator call was made.
const page = Object.fromEntries(['getByRole', 'getByTestId', 'getByLabel', 'getByText', 'locator'].map((name) => [name, (...args) => [name, ...args]]))

test('targets map to Playwright locators', () => {
  assert.deepEqual(locatorFor(page, { role: 'button', name: 'Save' }), ['getByRole', 'button', { name: 'Save' }])
  assert.deepEqual(locatorFor(page, { role: 'heading' }), ['getByRole', 'heading', undefined])
  assert.deepEqual(locatorFor(page, { testId: 'load' }), ['getByTestId', 'load'])
  assert.deepEqual(locatorFor(page, { label: 'Email' }), ['getByLabel', 'Email'])
  assert.deepEqual(locatorFor(page, { text: 'Welcome' }), ['getByText', 'Welcome'])
  assert.deepEqual(locatorFor(page, { selector: '#a > b' }), ['locator', '#a > b'])
})

test('targets read as the call they make', () => {
  assert.equal(describeTarget({ role: 'button', name: 'Save' }), 'getByRole("button", { name: "Save" })')
  assert.equal(describeTarget({ testId: 'load' }), 'getByTestId("load")')
  assert.equal(describeTarget({ selector: 'a[href]' }), 'locator("a[href]")')
})

test('a target needs exactly one way to find the element', () => {
  assert.throws(() => checkTarget(undefined), /target must be/)
  assert.throws(() => checkTarget([]), /target must be/)
  assert.throws(() => checkTarget({}), /none of them/)
  assert.throws(() => checkTarget({ testId: 'a', text: 'b' }), /testId and text/)
  assert.throws(() => checkTarget({ testId: 'a', name: 'b' }), /unexpected name/)
  assert.throws(() => checkTarget({ role: 'button', extra: 'x' }), /unexpected extra/)
  assert.throws(() => checkTarget({ testId: '' }), /non-empty string/)
  assert.throws(() => checkTarget({ testId: 3 }), /non-empty string/)
  assert.equal(checkTarget({ role: 'link', name: 'Home' }), 'role')
})
