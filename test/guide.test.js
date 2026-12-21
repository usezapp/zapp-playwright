import { test } from 'node:test'
import assert from 'node:assert/strict'
import { markFrom, noteSteps, pageTitle, stepTitle } from '../src/guide.js'

test('step titles name the target the way a person reads it', () => {
  assert.equal(stepTitle('Click', { role: 'button', name: 'Save' }), 'Click "Save"')
  assert.equal(stepTitle('Type in', { label: 'Email' }), 'Type in "Email"')
  assert.equal(stepTitle('Click', { testId: 'pay' }), 'Click "pay"')
  assert.equal(stepTitle('Select', { label: 'Country' }, 'Indonesia'), 'Select "Indonesia" in "Country"')
  assert.equal(stepTitle('Click', { role: 'button', name: 'x'.repeat(300) }).length < 100, true)
})

test('a page title is the host and the path, without the query', () => {
  assert.equal(pageTitle('https://app.test/'), 'Go to app.test')
  assert.equal(pageTitle('https://app.test/orders?id=1'), 'Go to app.test/orders')
  assert.equal(pageTitle('nonsense'), 'Go to a new page')
})

test('a mark is the centre of the element as a fraction of the viewport, and nothing outside it', () => {
  const view = { width: 1000, height: 500 }
  assert.deepEqual(markFrom({ x: 100, y: 50, width: 200, height: 100 }, view), { x: 0.2, y: 0.2 })
  assert.equal(markFrom({ x: 2000, y: 50, width: 20, height: 20 }, view), undefined)
  assert.equal(markFrom(null, view), undefined)
  assert.equal(markFrom({ x: 0, y: 0, width: 10, height: 10 }, { width: 0, height: 0 }), undefined)
})

test('note steps number only the steps that have a picture', () => {
  const steps = noteSteps([
    { png: Buffer.from('a'), title: 'Open', text: '', mark: { x: 0.5, y: 0.5 } },
    { png: null, title: 'Wait', text: 'Give it a second' },
    { png: Buffer.from('b'), text: 'No title' },
  ])
  assert.deepEqual(steps, [
    { image: 0, text: '', title: 'Open', mark: { x: 0.5, y: 0.5 } },
    { image: null, text: 'Give it a second', title: 'Wait' },
    { image: 1, text: 'No title' },
  ])
})
