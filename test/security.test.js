import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import { browserCommand, trustedOrigin } from '../src/auth.js'
import { cleanText, cleanUrl, body } from '../src/clean.js'
import { grants } from '../src/http.js'
import { createMcp } from '../src/mcp.js'

test('a server may only name its own origin or a known Zapp pair for sign-in', () => {
  for (const [server, web] of [
    ['https://zapp.example.com', 'https://zapp.example.com/app'],
    ['https://usezapp.app/app', 'https://usezapp.app'],
    ['https://app.usezapp.app', 'https://usezapp.app/app/oauth/token'],
    ['https://api.usezapp.app', 'https://usezapp.app/app'],
    ['https://api.7rfq6.usezapp.app', 'https://7rfq6.usezapp.app/app'],
    ['http://localhost:3000', 'http://127.0.0.1:5173/app'],
  ]) assert.equal(trustedOrigin(server, web), web)
  for (const [server, web] of [
    ['https://evil.example', 'https://usezapp.app/app'],
    ['https://evil.example', 'http://localhost:3000'],
    ['https://api.usezapp.app', 'https://7rfq6.usezapp.app/app'],
    ['http://zapp.example.com', 'https://zapp.example.com'],
  ]) assert.throws(() => trustedOrigin(server, web), /not its own address/)
})

test('the browser is opened without a shell, for http(s) links only', () => {
  const url = 'https://zapp.example.com/login?a=1&calc.exe'
  assert.deepEqual(browserCommand(url, 'win32'), ['rundll32', 'url.dll,FileProtocolHandler', url])
  assert.deepEqual(browserCommand(url, 'darwin'), ['open', url])
  assert.throws(() => browserCommand('file:///C:/Windows/System32/calc.exe', 'win32'), /http/)
})

test('pass, pwd, cvv and ssn are private as whole names; tokens in URL paths are hidden', () => {
  const value = JSON.parse(JSON.stringify(body(JSON.stringify({ pass: 'a', user_pwd: 'b', cvv: 'c', 'ssn.last': 'd', passphrase: 'e', passed: 3, bypass: 'x', className: 'y' })).value))
  assert.deepEqual(value, { pass: '[REDACTED]', user_pwd: '[REDACTED]', cvv: '[REDACTED]', 'ssn.last': '[REDACTED]', passphrase: '[REDACTED]', passed: 3, bypass: 'x', className: 'y' })
  assert.equal(cleanText('pwd: abc pass=def passed=3 PASS: ok'), 'pwd=[REDACTED] pass=[REDACTED] passed=3 PASS: ok')
  assert.equal(cleanUrl('https://a.test/reset-password/0123456789abcdef?x=1'), 'https://a.test/reset-password/[REDACTED]?x=1')
  assert.equal(cleanUrl('https://a.test/x/zk_abc/eyJhbGciOi.eyJzdWIiOi.c2lnbmF0dXJl'), 'https://a.test/x/[REDACTED]/[REDACTED]')
  assert.equal(cleanUrl('https://a.test/invite/short/token/list'), 'https://a.test/invite/short/token/list')
})

test('the HTTP transport keeps one owner per sign-in across token refreshes', () => {
  const { owner, bind } = grants()
  bind(undefined, { access_token: 'a1', refresh_token: 'r1' })
  bind(undefined, { access_token: 'b1', refresh_token: 's1' })
  assert.notEqual(owner('a1'), owner('b1'))
  const first = owner('a1')
  bind('r1', { access_token: 'a2', refresh_token: 'r2' })
  assert.equal(owner('a2'), first)
  assert.equal(owner('unknown-token'), 'unknown-token')
})

test('snapshot never returns what is in a password field', async (context) => {
  const page = createServer((_request, response) => {
    response.setHeader('Content-Type', 'text/html')
    response.end('<label>Password<input type="password" data-testid="pw" value="correct horse &quot;9"></label>')
  })
  await new Promise((resolve) => page.listen(0, '127.0.0.1', resolve))
  context.after(() => page.close())
  const mcp = createMcp({ getConfig: async () => ({ url: 'https://zapp.test', token: 'zk_test', workspace: 'w1' }) })
  context.after(() => mcp.close())
  const call = async (name, args = {}) => (await mcp.handle({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } })).result.content[0].text
  await call('start_session', { url: `http://127.0.0.1:${page.address().port}/`, title: 'pw' })
  const snapshot = await call('snapshot')
  assert.match(snapshot, /Password/)
  assert.doesNotMatch(snapshot, /horse/)
  await call('cancel')
})
