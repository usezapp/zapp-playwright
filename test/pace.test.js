import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { checkText, createPace, idleCuts, readingMs, shifted, trimFilter, trimIdle } from '../src/pace.js'

const cases = JSON.parse(readFileSync(new URL('./idle-cuts.json', import.meta.url), 'utf8'))
const request = ([offsetMs, durationMs, resourceType]) => ({ kind: 'http.request', offsetMs, data: { resourceType, ...(durationMs === null ? {} : { durationMs }) } })

for (const { name, shown, requests, cuts, shifts } of cases) {
  test(`idle cuts: ${name}`, () => {
    assert.deepEqual(idleCuts(shown, requests.map(request)), cuts)
    for (const [at, moved] of shifts) assert.equal(shifted(at, cuts), moved)
  })
}

test('a caption stays long enough to read, within limits', () => {
  assert.deepEqual([readingMs('Save'), readingMs('x'.repeat(40)), readingMs('x'.repeat(400))], [700, 1100, 2700])
})

test('an assertion says what was found', () => {
  const shown = { target: { role: 'button', name: 'Save' }, visible: true }
  const hidden = { target: { testId: 'menu' }, visible: false }
  assert.deepEqual([checkText(shown, true), checkText(shown, false)], ['"Save" is visible', '"Save" is not visible'])
  assert.deepEqual([checkText(hidden, true), checkText(hidden, false)], ['"menu" is not visible', '"menu" is visible'])
  assert.equal(checkText({ target: { testId: 'list' }, text: '#1002' }, false), 'Does not contain "#1002"')
  assert.equal(checkText({ url: '/done' }, true), 'URL contains /done')
})

test('the overlay shows over a dialog, stays out of snapshots and targets, and never holds a password', async (context) => {
  const { chromium } = await import('playwright-core')
  const browser = await chromium.launch({ channel: 'chrome' })
  context.after(() => browser.close())
  const viewport = { width: 800, height: 600 }
  const page = await browser.newPage({ viewport })
  await page.setContent(`<meta http-equiv="Content-Security-Policy" content="style-src 'none'"><dialog><label>Name<input></label><label>Pin<input type="password"></label></dialog><script>document.querySelector('dialog').showModal()</script>`)
  const before = await page.locator('body').ariaSnapshot()
  const started = Date.now()
  const pace = createPace(page, { offset: () => Date.now() - started }, viewport)
  const inside = () => page.evaluate(() => {
    const { host, layer, cursor } = window[Symbol.for('zapp.overlay')]
    return { text: layer.textContent, open: host.matches(':popover-open'), cursor: cursor.getBoundingClientRect().width }
  })

  await pace.caption('Overlay words')
  const name = await pace.point(page.getByLabel('Name'), 1000)
  assert.equal(name.typable, true)
  await pace.type(name, 'Ada')
  assert.deepEqual(await inside(), { text: 'AdaOverlay words', open: true, cursor: 30 })
  assert.equal(await page.getByLabel('Name').inputValue(), '', 'typing is only drawn')

  const pin = await pace.point(page.getByLabel('Pin'), 1000)
  assert.equal(pin.typable, false)
  await pace.type(pin, 'hunter2')
  assert.equal((await inside()).text, '••••••••Overlay words')

  assert.equal(await page.getByText('Overlay words').count(), 0)
  assert.equal(await page.locator('body').ariaSnapshot(), before)
  await page.getByLabel('Name').click({ timeout: 1000 })
})

test('the filter fills still frames in before it drops the cuts', () => {
  assert.equal(trimFilter([[1000, 2500], [4000, 9000]]), "fps=25,select='not(gte(t,1.000)*lt(t,2.500)+gte(t,4.000)*lt(t,9.000))',setpts=N/(25*TB)")
})

test('a video that cannot be cut keeps its own times and says why', async () => {
  const recording = { durationMs: 11000, events: [{ kind: 'action.api', offsetMs: 9000, data: {} }], warnings: [] }
  const result = await trimIdle('/nonexistent/zapp.webm', [[0, 2000], [9000, 11000]], recording)
  assert.deepEqual([result.durationMs, result.events], [recording.durationMs, recording.events])
  assert.match(result.warnings[0], /^Idle time was not cut from the video: /)
})
