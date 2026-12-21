import { test } from 'node:test'
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { createServer } from 'node:net'
import { createServer as createHttpServer } from 'node:http'
import { createMcp, validate } from '../src/mcp.js'

const config = { url: 'https://zapp.test', token: 'zk_test', workspace: 'w1' }
const call = async (mcp, name, args = {}) => {
  const response = await mcp.handle({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } })
  const [content] = response.result.content
  return { error: Boolean(response.result.isError), content, value: content.type === 'text' && !response.result.isError ? JSON.parse(content.text) : content.text }
}

test('tools/list names every tool with a schema', async () => {
  const response = await createMcp().handle({ jsonrpc: '2.0', id: 1, method: 'tools/list' })
  assert.deepEqual(response.result.tools.map((tool) => tool.name), [
    'login', 'start_session', 'navigate', 'click', 'fill', 'press', 'select', 'snapshot', 'screenshot', 'expect', 'note', 'finish', 'cancel',
    'get_report', 'get_actions', 'get_console_logs', 'get_network_requests', 'get_network_request',
    'get_user_steps', 'get_report_chapters', 'list_screens', 'get_screen_at', 'get_frame', 'add_comment',
  ])
  assert.ok(response.result.tools.every((tool) => tool.description && tool.inputSchema.type === 'object'))
})

test('initialize answers with the tools capability; notifications get no reply', async () => {
  const mcp = createMcp()
  const response = await mcp.handle({ jsonrpc: '2.0', id: 0, method: 'initialize', params: { protocolVersion: '2025-06-18' } })
  assert.equal(response.result.protocolVersion, '2025-06-18')
  assert.deepEqual(response.result.capabilities, { tools: {} })
  assert.equal(response.result.serverInfo.name, 'zapp-playwright')
  assert.equal(await mcp.handle({ jsonrpc: '2.0', method: 'notifications/initialized' }), undefined)
  assert.equal((await mcp.handle({ jsonrpc: '2.0', id: 2, method: 'nope' })).error.code, -32601)
  assert.equal((await mcp.handle({ jsonrpc: '2.0', id: 3, method: 'tools/call', params: { name: 'nope' } })).error.code, -32602)
})

test('arguments are validated before a tool runs', async () => {
  const mcp = createMcp({ getConfig: async () => config })
  assert.match((await call(mcp, 'navigate')).value, /url is required/)
  assert.match((await call(mcp, 'navigate', { url: 5 })).value, /url must be a string/)
  assert.match((await call(mcp, 'click', { target: { testId: 'x', bogus: 1 } })).value, /target.bogus is not a known argument/)
  assert.match((await call(mcp, 'finish', { verdict: 'maybe', summary: 's' })).value, /verdict must be one of pass, fail/)
  assert.match((await call(mcp, 'start_session', { url: 'file:///etc/passwd', title: 't' })).value, /Only http\(s\)/)
  assert.match((await call(mcp, 'start_session', { url: 'x', title: 't', viewport: { width: 'wide' } })).value, /viewport.width must be a number/)
  assert.equal((await call(mcp, 'click', { target: { testId: 'x' } })).value, 'No session. Call start_session first.')
  assert.equal(validate({ type: 'object', properties: {} }, 'x'), 'arguments must be an object')
})

test('start_session says to sign in when there is no sign-in, without opening a browser', async () => {
  const mcp = createMcp({ getConfig: async () => ({}), launchBrowser: () => assert.fail('no browser') })
  const result = await call(mcp, 'start_session', { url: 'http://x.test', title: 't' })
  assert.ok(result.error)
  assert.match(result.value, /Run `bunx @usezapp\/playwright login` first/)
})

test('login tool answers with the sign-in URL while the user signs in, never asks on stdin, and is a no-op once signed in', async () => {
  let finish
  let chose
  const signIn = ({ workspace, choose, log }) => {
    log('Opening the browser to sign in to Zapp. If it does not open, visit:\nhttps://zapp.test/app/oauth/authorize?x=1')
    return new Promise((resolve) => (finish = async () => { chose = await choose([{ id: 'w1', name: 'A' }, { id: 'w2', name: 'B' }]); resolve({ workspace: { name: chose.name } }) }))
  }
  let stored = {}
  const mcp = createMcp({ getConfig: async () => stored, signIn })
  const first = await call(mcp, 'login')
  assert.equal(first.value.waitingForSignIn, true)
  assert.equal(first.value.url, 'https://zapp.test/app/oauth/authorize?x=1')
  assert.equal((await call(mcp, 'login')).value.url, first.value.url, 'a second call joins the pending sign-in')
  await finish()
  assert.equal(chose.id, 'w1')
  stored = config
  assert.deepEqual((await call(mcp, 'login')).value, { signedIn: true, workspace: 'w1' })
})

test('login tool reports a failed sign-in', async () => {
  const signIn = () => Promise.reject(new Error('Zapp server config: HTTP 500'))
  const mcp = createMcp({ getConfig: async () => ({}), signIn })
  const result = await call(mcp, 'login')
  assert.ok(result.error)
  assert.equal(result.value, 'Zapp server config: HTTP 500')
})

async function freePort() {
  const server = createServer()
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve))
  const { port } = server.address()
  await new Promise((resolve) => server.close(resolve))
  return port
}

test('cdpEndpoint only accepts a URL on this machine', async () => {
  const mcp = createMcp({ getConfig: async () => config, launchBrowser: () => assert.fail('no browser') })
  for (const endpoint of ['http://evil.test:9333', 'ftp://127.0.0.1:9333', 'nonsense']) {
    const result = await call(mcp, 'start_session', { url: 'http://x.test', title: 't', cdpEndpoint: endpoint })
    assert.ok(result.error, endpoint)
    assert.match(result.value, /cdpEndpoint must be|not a valid URL/)
  }
})

test('a session on a browser that is already running leaves that browser open', async (context) => {
  const { chromium } = await import('playwright-core')
  const port = await freePort()
  const running = await chromium.launch({ channel: 'chrome', args: [`--remote-debugging-port=${port}`] })
  context.after(() => running.close())
  const endpoint = `http://127.0.0.1:${port}`
  const uploads = []
  const mcp = createMcp({ getConfig: async () => config, upload: async (cfg, report) => { uploads.push(report); return 'https://zapp.test/s/cdp' } })
  context.after(() => mcp.close())

  assert.equal((await call(mcp, 'start_session', { url: 'about:blank', title: 'Attached', cdpEndpoint: endpoint })).value.started, true)
  assert.equal((await call(mcp, 'finish', { verdict: 'pass', summary: 'ok' })).value.url, 'https://zapp.test/s/cdp')
  assert.equal(uploads.length, 1)
  assert.equal((await fetch(`${endpoint}/json/version`)).ok, true, 'the browser is still running')
})

test('a session against the example app records steps and uploads once, without the typed value', async (context) => {
  const port = await freePort()
  const app = spawn(process.execPath, ['example/server.js'], { env: { ...process.env, PORT: String(port) }, stdio: 'ignore' })
  context.after(() => app.kill())
  const base = `http://127.0.0.1:${port}`
  for (let tries = 0; ; tries++) {
    try { await fetch(base); break } catch { if (tries > 50) throw new Error('example server did not start'); await new Promise((resolve) => setTimeout(resolve, 100)) }
  }

  const uploads = []
  const mcp = createMcp({ getConfig: async () => config, upload: async (cfg, report) => { uploads.push({ cfg, report }); return 'https://zapp.test/s/e2e' } })
  context.after(() => mcp.close())

  assert.equal((await call(mcp, 'start_session', { url: base, title: 'Orders load' })).value.started, true)
  assert.match((await call(mcp, 'start_session', { url: base, title: 'again' })).value, /already running/)
  const snapshot = (await call(mcp, 'snapshot')).value
  assert.match(snapshot.tree, /button "Load orders"/)
  assert.ok(snapshot.testIds.some((item) => item.testId === 'load'))
  assert.equal((await call(mcp, 'screenshot')).content.type, 'image')
  await call(mcp, 'note', { text: 'Loading the orders list' })
  assert.ok((await call(mcp, 'click', { target: { role: 'button', name: 'Load orders' } })).value.clicked)
  assert.equal((await call(mcp, 'expect', { target: { testId: 'orders' }, text: '#1002 Grinder' })).value.pass, true)
  const missing = (await call(mcp, 'expect', { target: { text: 'Nothing like this' }, visible: true })).value
  assert.equal(missing.pass, false)
  assert.ok(missing.message)
  assert.equal((await call(mcp, 'expect', { url: '/nowhere' })).value.pass, false)
  assert.match((await call(mcp, 'click', { target: { testId: 'absent' } })).value, /Timeout|waiting for/)

  for (const bad of ['data:text/html,<p>x</p>', 'file:///etc/hosts', 'javascript:alert(1)', 'chrome://version', 'about:srcdoc', 'nonsense']) {
    const result = await call(mcp, 'navigate', { url: bad })
    assert.ok(result.error, bad)
    assert.match(result.value, /allowed|not a valid/)
  }
  assert.equal((await call(mcp, 'navigate', { url: 'about:blank' })).error, false)

  // A page that posts what was typed in: the typed value must not reach the report.
  const form = createHttpServer((request, response) => {
    if (request.method === 'POST') { request.resume(); return response.end('{}') }
    response.setHeader('Content-Type', 'text/html')
    response.end(`<label>Secret<input></label><button onclick="fetch('/save',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({secret:document.querySelector('input').value,keep:'visible'})})">Send</button>`)
  })
  await new Promise((resolve) => form.listen(0, '127.0.0.1', resolve))
  context.after(() => form.close())
  await call(mcp, 'navigate', { url: `http://127.0.0.1:${form.address().port}/` })
  await call(mcp, 'fill', { target: { label: 'Secret' }, value: 'hunter2-password' })
  await call(mcp, 'click', { target: { role: 'button', name: 'Send' } })
  await call(mcp, 'press', { key: 'Enter' })

  const done = await call(mcp, 'finish', { verdict: 'pass', summary: 'Orders show up.' })
  assert.deepEqual([done.value.url, done.value.verdict, done.value.assertions], ['https://zapp.test/s/e2e', 'pass', { passed: 1, failed: 2 }])
  assert.match(done.value.summary, /writes: POST \/save 200/)

  assert.equal(uploads.length, 1)
  const { cfg, report } = uploads[0]
  assert.deepEqual(cfg, config)
  assert.equal(report.title, 'PASS · Orders load')
  assert.ok(report.video.length > 0)
  const steps = report.events.filter((event) => event.category === 'action').map((event) => [event.kind, event.data.targetLabel, event.data.failed])
  assert.deepEqual(steps.slice(0, 5), [
    ['action.api', `goto ${base}/`, false], // cleanText normalizes and redacts URLs
    ['action.step', 'Note: Loading the orders list', false],
    ['action.api', 'click getByRole("button", { name: "Load orders" })', false],
    ['action.expect', 'expect getByTestId("orders") contains "#1002 Grinder"', false],
    ['action.expect', 'expect getByText("Nothing like this") visible', true],
  ])
  assert.ok(steps.some(([kind, label, failed]) => kind === 'action.api' && label.startsWith('fill getByLabel("Secret")') && !failed))
  assert.ok(steps.at(-1)[1].startsWith('Verdict PASS: Orders show up.'))
  assert.ok(report.events.some((event) => event.category === 'network' && event.data.url.endsWith('/api/orders')))
  assert.ok(report.events.some((event) => event.category === 'console' && event.data.message === 'loading orders'))
  assert.ok(!JSON.stringify(report).includes('hunter2'))
  const post = report.events.find((event) => event.details?.request?.method === 'POST' && event.data.url.endsWith('/save'))
  assert.deepEqual(post.details.request.body.value, { secret: '[REDACTED]', keep: 'visible' })
  assert.deepEqual(report.events.map((event) => event.offsetMs), report.events.map((event) => event.offsetMs).sort((a, b) => a - b))
  assert.equal((await call(mcp, 'cancel')).value.cancelled, false, 'the session is over after finish')
})

test('a guide session turns each action into a step with a screenshot, a click mark and the agent\'s words', async (context) => {
  const port = await freePort()
  const app = spawn(process.execPath, ['example/server.js'], { env: { ...process.env, PORT: String(port) }, stdio: 'ignore' })
  context.after(() => app.kill())
  const base = `http://127.0.0.1:${port}`
  for (let tries = 0; ; tries++) {
    try { await fetch(base); break } catch { if (tries > 50) throw new Error('example server did not start'); await new Promise((resolve) => setTimeout(resolve, 100)) }
  }

  const published = []
  const mcp = createMcp({
    getConfig: async () => config,
    upload: () => assert.fail('a guide is not a video report'),
    publishGuide: async (cfg, guide) => { published.push({ cfg, guide }); return { url: 'https://zapp.test/s/g1', notesUrl: 'https://zapp.test/n/g1', steps: guide.shots.length } },
  })
  context.after(() => mcp.close())

  const started = (await call(mcp, 'start_session', { url: base, title: 'Load the orders', mode: 'guide' })).value
  assert.deepEqual([started.started, started.step], [true, 1])
  await call(mcp, 'note', { text: 'This fetches the list.', title: 'Load the orders' })
  assert.deepEqual([(await call(mcp, 'click', { target: { role: 'button', name: 'Load orders' } })).value.step], [2])
  assert.equal((await call(mcp, 'expect', { target: { testId: 'orders' }, text: '#1002 Grinder' })).value.pass, true)
  assert.match((await call(mcp, 'click', { target: { testId: 'absent' } })).value, /Timeout|waiting for/)
  await call(mcp, 'note', { text: 'Every order is listed now.' })
  assert.match((await call(mcp, 'note', { text: '   ' })).value, /needs some text/)

  const done = await call(mcp, 'finish', { summary: 'How to load the orders' })
  assert.deepEqual(done.value, { url: 'https://zapp.test/s/g1', notesUrl: 'https://zapp.test/n/g1', steps: 3 })
  assert.equal(published.length, 1)
  const { shots, title, events } = published[0].guide
  assert.equal(title, 'Load the orders')
  assert.match(shots[0].title, /^Go to 127\.0\.0\.1/)
  assert.deepEqual([shots[1].title, shots[1].text], ['Load the orders', 'This fetches the list.'])
  assert.deepEqual([shots[2].png, shots[2].text, shots[2].title], [null, 'Every order is listed now.', undefined])
  for (const shot of shots.slice(0, 2)) assert.equal(shot.png.subarray(0, 4).toString('hex'), '89504e47')
  assert.equal(shots[0].mark, undefined)
  assert.ok(shots[1].mark.x > 0 && shots[1].mark.x < 1 && shots[1].mark.y > 0 && shots[1].mark.y < 1)
  assert.ok(events.some((event) => event.kind === 'action.expect'))
  assert.match((await call(mcp, 'finish', { summary: 'again' })).value, /No session/)
})

test('a proof session still needs a verdict', async (context) => {
  const mcp = createMcp({ getConfig: async () => config, upload: async () => 'https://zapp.test/s/x' })
  context.after(() => mcp.close())
  assert.equal((await call(mcp, 'start_session', { url: 'about:blank', title: 'p' })).value.started, true)
  assert.match((await call(mcp, 'finish', { summary: 's' })).value, /verdict is required/)
})

test('the stdio server answers one JSON message per line', async () => {
  const child = spawn(process.execPath, ['src/cli.js', 'mcp'], { stdio: ['pipe', 'pipe', 'inherit'], env: { ...process.env, ZAPP_CONFIG_DIR: '/nonexistent' } })
  let out = ''
  child.stdout.on('data', (chunk) => { out += chunk })
  child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: {} })}\n`)
  child.stdin.write('not json\n')
  child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'tools/list' })}\n`)
  child.stdin.end()
  await new Promise((resolve) => child.on('close', resolve))
  const lines = out.trim().split('\n').map((line) => JSON.parse(line))
  assert.equal(lines.length, 3)
  const byId = (id) => lines.find((line) => line.id === id)
  assert.equal(byId(1).result.serverInfo.name, 'zapp-playwright')
  assert.equal(byId(null).error.code, -32700)
  assert.equal(byId(2).result.tools.length, 24)
})
