import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { createServer } from 'node:http'
import { mkdtemp, stat } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import {
  authorizeUrl, credentialsPath, fresh, loadCredentials, login, logout, pkce, randomString, resolveConfig, saveCredentials, setWorkspace,
} from '../src/auth.js'

process.env.ZAPP_CONFIG_DIR = await mkdtemp(join(tmpdir(), 'zapp-config-'))
for (const name of ['ZAPP_URL', 'ZAPP_TOKEN', 'ZAPP_WORKSPACE']) delete process.env[name]

// A fake Zapp: OAuth discovery, registration, authorize (redirects straight back), token and workspaces.
async function fakeZapp({ workspaces = [{ id: 'w1', name: 'Acme', role: 'owner' }], tamperState = false } = {}) {
  const seen = { registrations: [], authorize: [], tokens: [], workspaceAuth: [] }
  let origin
  const server = createServer(async (request, response) => {
    const url = new URL(request.url, origin)
    let raw = ''
    for await (const chunk of request) raw += chunk
    const json = (value, status = 200) => { response.statusCode = status; response.setHeader('Content-Type', 'application/json'); response.end(JSON.stringify(value)) }
    if (url.pathname === '/.well-known/oauth-authorization-server') {
      return json({ authorization_endpoint: `${origin}/oauth/authorize`, token_endpoint: `${origin}/oauth/token`, registration_endpoint: `${origin}/oauth/register` })
    }
    if (url.pathname === '/oauth/register') { seen.registrations.push(JSON.parse(raw)); return json({ client_id: 'client-1' }, 201) }
    if (url.pathname === '/oauth/authorize') {
      seen.authorize.push(Object.fromEntries(url.searchParams))
      const back = new URL(url.searchParams.get('redirect_uri'))
      back.searchParams.set('code', 'code-1')
      back.searchParams.set('state', tamperState ? 'wrong' : url.searchParams.get('state'))
      response.statusCode = 302
      response.setHeader('Location', back.href)
      return response.end()
    }
    if (url.pathname === '/oauth/token') {
      const params = Object.fromEntries(new URLSearchParams(raw))
      seen.tokens.push(params)
      if (params.grant_type === 'refresh_token' && params.refresh_token !== 'refresh-1') return json({ error: 'invalid_grant', error_description: 'bad refresh token' }, 400)
      return json({ access_token: `zk_${seen.tokens.length}`, refresh_token: 'refresh-1', expires_in: 3600, scope: 'capture mcp' })
    }
    if (url.pathname === '/api/v1/workspaces') { seen.workspaceAuth.push(request.headers.authorization); return json({ items: workspaces }) }
    response.statusCode = 404
    response.end()
  })
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve))
  origin = `http://127.0.0.1:${server.address().port}`
  return { origin, seen, close: () => { server.close(); server.closeAllConnections() } }
}

const follow = (url) => { fetch(url).catch(() => {}) } // stands in for the browser: follows the redirect to the loopback server

test('pkce challenge is the S256 of the verifier, and state is random', () => {
  const { verifier, challenge } = pkce()
  assert.match(verifier, /^[A-Za-z0-9_-]{43}$/)
  assert.equal(challenge, createHash('sha256').update(verifier).digest('base64url'))
  assert.notEqual(pkce().verifier, verifier)
  assert.notEqual(randomString(16), randomString(16))
})

test('authorize url carries PKCE, state, client and the capture mcp scope', () => {
  const url = new URL(authorizeUrl('https://z.test/oauth/authorize', { clientId: 'c', redirectUri: 'http://127.0.0.1:9/callback', challenge: 'ch', state: 'st' }))
  assert.deepEqual(Object.fromEntries(url.searchParams), {
    response_type: 'code', client_id: 'c', redirect_uri: 'http://127.0.0.1:9/callback', code_challenge: 'ch',
    code_challenge_method: 'S256', state: 'st', scope: 'capture mcp',
  })
})

test('credentials are stored readable only by the user, and a missing file is empty', async () => {
  await saveCredentials({ origin: 'https://z.test', access_token: 'zk_x' })
  assert.equal((await stat(credentialsPath())).mode & 0o777, 0o600)
  assert.deepEqual(await loadCredentials(), { origin: 'https://z.test', access_token: 'zk_x' })
  await logout()
  assert.deepEqual(await loadCredentials(), { clients: {} })
})

test('login registers once, exchanges the code with the verifier and stores the workspace', async () => {
  const zapp = await fakeZapp()
  try {
    await logout()
    const credentials = await login({ url: zapp.origin, open: follow, log: () => {} })
    assert.equal(zapp.seen.registrations.length, 1)
    assert.equal(zapp.seen.registrations[0].client_name, 'zapp-playwright')
    assert.match(zapp.seen.registrations[0].redirect_uris[0], /^http:\/\/127\.0\.0\.1:\d+\/callback$/)
    const [authorize] = zapp.seen.authorize
    assert.equal(authorize.scope, 'capture mcp')
    assert.equal(authorize.code_challenge_method, 'S256')
    const [exchange] = zapp.seen.tokens
    assert.equal(exchange.grant_type, 'authorization_code')
    assert.equal(exchange.code, 'code-1')
    assert.equal(exchange.client_id, 'client-1')
    assert.equal(exchange.redirect_uri, authorize.redirect_uri)
    assert.equal(createHash('sha256').update(exchange.code_verifier).digest('base64url'), authorize.code_challenge)
    assert.deepEqual(zapp.seen.workspaceAuth, ['Bearer zk_1'])
    assert.equal(credentials.workspace.id, 'w1')
    assert.equal((await loadCredentials()).access_token, 'zk_1')
    await login({ url: zapp.origin, open: follow, log: () => {} })
    assert.equal(zapp.seen.registrations.length, 1, 'client_id is cached per origin')
  } finally {
    zapp.close()
  }
})

test('login with several workspaces asks, and --workspace skips the question', async () => {
  const workspaces = [{ id: 'w1', name: 'Acme', role: 'owner' }, { id: 'w2', name: 'Beta', role: 'member' }]
  const zapp = await fakeZapp({ workspaces })
  try {
    const asked = await login({ url: zapp.origin, open: follow, log: () => {}, choose: async (items) => items[1] })
    assert.equal(asked.workspace.id, 'w2')
    const given = await login({ url: zapp.origin, open: follow, log: () => {}, workspace: 'w1', choose: async () => assert.fail('must not ask') })
    assert.equal(given.workspace.id, 'w1')
    await assert.rejects(login({ url: zapp.origin, open: follow, log: () => {}, workspace: 'nope' }), /no workspace nope/)
    const switched = await setWorkspace('w2')
    assert.equal(switched.current, 'w2')
    assert.equal((await loadCredentials()).workspace.id, 'w2')
    assert.deepEqual((await setWorkspace()).items.map((item) => item.id), ['w1', 'w2'])
  } finally {
    zapp.close()
  }
})

test('login ignores a redirect with the wrong state, and honors an error only with the right one', async () => {
  const zapp = await fakeZapp({ tamperState: true })
  try {
    await assert.rejects(login({ url: zapp.origin, open: follow, log: () => {}, timeoutMs: 700 }), /timed out/)
  } finally {
    zapp.close()
  }
  const fake = await fakeZapp()
  try {
    await assert.rejects(login({
      url: fake.origin, log: () => {}, timeoutMs: 5000,
      open: (url) => {
        const { redirect_uri: redirect, state } = Object.fromEntries(new URL(url).searchParams)
        const base = new URL(redirect).origin
        void (async () => {
          assert.equal((await fetch(`${base}/callback?error=access_denied&state=forged`)).status, 400)
          assert.equal((await fetch(`${base}/callback?error=access_denied&state=${state}&error_description=no`)).status, 400)
          assert.equal((await fetch(`${base}/callback?code=late&state=${state}`).catch(() => ({ status: 'closed' }))).status !== 200, true)
        })()
      },
    }), /sign-in was refused: no/)
  } finally {
    fake.close()
  }
})

test('two processes refreshing at once refresh once; the folder is private', async () => {
  const zapp = await fakeZapp()
  try {
    await login({ url: zapp.origin, open: follow, log: () => {} })
    await saveCredentials({ ...(await loadCredentials()), expires_at: Date.now() - 1000 })
    const before = zapp.seen.tokens.length
    const [a, b] = await Promise.all([fresh(), fresh()])
    assert.equal(zapp.seen.tokens.length, before + 1)
    assert.equal(a.access_token, b.access_token)
    assert.equal((await stat(join(credentialsPath(), '..'))).mode & 0o777, 0o700)
  } finally {
    zapp.close()
  }
})

test('an expired token is refreshed and saved; a rejected refresh asks to sign in again', async () => {
  const zapp = await fakeZapp()
  try {
    await login({ url: zapp.origin, open: follow, log: () => {} })
    await saveCredentials({ ...(await loadCredentials()), expires_at: Date.now() - 1000 })
    const renewed = await fresh()
    assert.equal(zapp.seen.tokens.at(-1).grant_type, 'refresh_token')
    assert.equal(zapp.seen.tokens.at(-1).client_id, 'client-1')
    assert.equal(renewed.access_token, `zk_${zapp.seen.tokens.length}`)
    assert.ok(renewed.expires_at > Date.now())
    assert.equal((await loadCredentials()).access_token, renewed.access_token)
    const calls = zapp.seen.tokens.length
    await fresh()
    assert.equal(zapp.seen.tokens.length, calls, 'a valid token is not refreshed')

    await saveCredentials({ ...(await loadCredentials()), expires_at: 0, refresh_token: 'revoked' })
    await assert.rejects(fresh(), /session expired.*login/s)
  } finally {
    zapp.close()
  }
})

test('environment variables override the stored sign-in', async () => {
  await saveCredentials({ origin: 'https://z.test', access_token: 'zk_stored', expires_at: Date.now() + 3_600_000, workspace: { id: 'w1', name: 'A' } })
  assert.deepEqual(await resolveConfig(), { url: 'https://z.test', token: 'zk_stored', workspace: 'w1' })
  assert.deepEqual(await resolveConfig({ workspace: 'w9' }), { url: 'https://z.test', token: 'zk_stored', workspace: 'w9' })
  assert.deepEqual(await resolveConfig({ url: 'https://other.test', token: 'zk_env', workspace: 'w2' }), { url: 'https://other.test', token: 'zk_env', workspace: 'w2' })
  assert.equal((await resolveConfig({ url: 'https://other.test' })).token, undefined, 'the stored token never goes to another server')
  await logout()
  assert.equal((await resolveConfig()).token, undefined)
})
