import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import { gunzipSync } from 'node:zlib'
import { actionEvents, networkSummary, upload } from '../src/reporter.js'

test('network summary lists writes and counts failures and console errors', () => {
  const request = (method, url, status, extra = {}) => ({ category: 'network', data: { method, url, status, ...extra } })
  assert.equal(networkSummary([
    request('GET', 'https://app.test/api/users?page=1', 200),
    request('POST', 'https://app.test/api/users', 201),
    request('PATCH', 'https://app.test/api/users/7', 500),
    request('DELETE', 'https://app.test/api/users/7', undefined, { failed: true }),
    { category: 'console', data: { level: 'error', message: 'boom' } },
    { category: 'console', data: { level: 'log', message: 'ok' } },
  ]), 'writes: POST /api/users 201, PATCH /api/users/7 500, DELETE /api/users/7 failed · failed requests: 2 · console errors: 1')
  assert.equal(networkSummary([]), 'writes: none · failed requests: 0 · console errors: 0')
})

test('steps and assertions become action events on the video clock', () => {
  const at = (ms) => new Date(1_000_000 + ms)
  const events = actionEvents([
    { category: 'fixture', title: 'page', startTime: at(-50), duration: 5, steps: [] },
    { category: 'test.step', title: 'Open checkout', startTime: at(100), duration: 900, steps: [
      { category: 'pw:api', title: "Click getByTestId('pay')", startTime: at(200), duration: 40, steps: [] },
      { category: 'expect', title: 'Expect "toBeVisible"', location: { file: '/repo/e2e/pay.spec.ts', line: 12 }, startTime: at(300), duration: 5000, error: { message: '\x1b[31mTimed out\x1b[39m\nwaiting for receipt\nmore\nmore' }, steps: [] },
    ] },
  ], 1_000_000)
  assert.deepEqual(events.map((event) => [event.kind, event.offsetMs, event.data.failed]), [
    ['action.step', 100, false], ['action.api', 200, false], ['action.expect', 300, true],
  ])
  assert.equal(events[2].data.message, 'Timed out\nwaiting for receipt\nmore')
  assert.equal(events[2].data.targetLabel, 'Expect "toBeVisible" · pay.spec.ts:12')
})

test('upload drafts, sends the video and gzipped events, then publishes', async () => {
  const seen = []
  const server = createServer(async (request, response) => {
    const chunks = []
    for await (const chunk of request) chunks.push(chunk)
    seen.push({ method: request.method, url: request.url, headers: request.headers, body: Buffer.concat(chunks) })
    response.setHeader('Content-Type', 'application/json')
    if (request.url.endsWith('/upload-sessions')) return response.end(JSON.stringify({ bugReportId: 'r1' }))
    if (request.url.endsWith('/finalize')) return response.end(JSON.stringify({ shareUrl: 'https://zapp.test/s/r1' }))
    response.statusCode = 204
    response.end()
  })
  await new Promise((resolve) => server.listen(0, resolve))
  try {
    const config = { url: `http://127.0.0.1:${server.address().port}`, token: 'zk_test', workspace: 'w1' }
    const link = await upload(config, {
      title: 'PASS · demo', description: 'd', environment: {}, video: Buffer.from('webm'),
      events: [{ category: 'console', kind: 'console.log', offsetMs: 5, data: { message: 'hi' } }], durationMs: 1234.4,
    })
    assert.equal(link, 'https://zapp.test/s/r1')
    assert.deepEqual(seen.map((call) => `${call.method} ${call.url}`), [
      'POST /api/v1/captures/upload-sessions', 'PUT /api/v1/captures/r1/upload/capture',
      'PUT /api/v1/captures/r1/upload/debugger', 'POST /api/v1/captures/r1/finalize',
    ])
    assert.ok(seen.every((call) => call.headers.authorization === 'Bearer zk_test' && call.headers['x-zapp-workspace'] === 'w1'))
    assert.equal(seen[1].body.toString(), 'webm')
    const debuggerPayload = JSON.parse(gunzipSync(seen[2].body))
    assert.equal(debuggerPayload.durationMs, 1234)
    assert.equal(debuggerPayload.events.length, 1)
    assert.deepEqual(JSON.parse(seen[3].body), { debuggerContentEncoding: 'gzip' })
  } finally {
    server.close()
  }
})
