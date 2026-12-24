// Sign-in with your Zapp account (OAuth 2.1, authorization code + PKCE, public client, loopback redirect) and the
// stored credentials the reporter and the MCP server use. Environment variables always win, for CI.
//
// Requests made against the Zapp origin:
//   GET  /.well-known/oauth-authorization-server
//   POST <registration_endpoint>   {client_name, redirect_uris}            -> {client_id}   (cached per origin)
//   GET  <authorization_endpoint>  in the browser, PKCE S256 + state + scope "capture mcp"
//   POST <token_endpoint>          form: authorization_code | refresh_token -> {access_token, refresh_token, expires_in, scope}
//   GET  /api/v1/workspaces        Bearer token                             -> {items: [{id, name, role}]}

import { createHash, randomBytes } from 'node:crypto'
import { createServer } from 'node:http'
import { spawn } from 'node:child_process'
import { chmod, mkdir, open, readFile, rename, stat, unlink, writeFile } from 'node:fs/promises'
import { homedir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline/promises'

export const DEFAULT_URL = 'https://usezapp.app/app'
export const SCOPE = 'capture mcp'
export const LOGIN_HINT = 'Run `bunx @usezapp/playwright login` first'

const REFRESH_MARGIN_MS = 60_000
const LOGIN_TIMEOUT_MS = 5 * 60_000

// PKCE and state

export const randomString = (bytes) => randomBytes(bytes).toString('base64url')

export function pkce() {
  const verifier = randomString(32)
  return { verifier, challenge: createHash('sha256').update(verifier).digest('base64url') }
}

export function authorizeUrl(endpoint, { clientId, redirectUri, challenge, state }) {
  const url = new URL(endpoint)
  for (const [key, value] of Object.entries({
    response_type: 'code', client_id: clientId, redirect_uri: redirectUri, code_challenge: challenge,
    code_challenge_method: 'S256', state, scope: SCOPE,
  })) url.searchParams.set(key, value)
  return url.href
}

// Credentials file: { origin, access_token, refresh_token, expires_at, token_endpoint, workspace: {id, name}, email?,
// clients: { [origin]: client_id } }. `expires_at` is epoch milliseconds.

export const credentialsPath = () => join(process.env.ZAPP_CONFIG_DIR ?? join(homedir(), '.config', 'zapp'), 'credentials.json')

export async function loadCredentials() {
  try {
    return JSON.parse(await readFile(credentialsPath(), 'utf8'))
  } catch {
    return {}
  }
}

export async function saveCredentials(data) {
  const path = credentialsPath()
  const dir = join(path, '..')
  await mkdir(dir, { recursive: true, mode: 0o700 })
  await chmod(dir, 0o700) // also when the folder already existed
  const temp = `${path}.${process.pid}.tmp`
  await writeFile(temp, JSON.stringify(data, null, 2), { mode: 0o600 })
  await chmod(temp, 0o600)
  await rename(temp, path)
}

// A lock file made with an exclusive create, so two processes do not refresh (and rotate) the same refresh token
// at once. A lock older than STALE_LOCK_MS is taken over: its owner died.
const STALE_LOCK_MS = 30_000
const LOCK_WAIT_MS = 15_000

async function withLock(task) {
  const lock = `${credentialsPath()}.lock`
  await mkdir(join(lock, '..'), { recursive: true, mode: 0o700 })
  const deadline = Date.now() + LOCK_WAIT_MS
  for (;;) {
    try {
      await (await open(lock, 'wx', 0o600)).close()
      break
    } catch (error) {
      if (error.code !== 'EEXIST') throw error
      const age = await stat(lock).then((info) => Date.now() - info.mtimeMs, () => 0)
      if (age > STALE_LOCK_MS) await unlink(lock).catch(() => {})
      else if (Date.now() > deadline) throw new Error(`could not lock ${lock}; remove it if no other zapp-playwright is running`)
      else await new Promise((resolve) => setTimeout(resolve, 100))
    }
  }
  try {
    return await task()
  } finally {
    await unlink(lock).catch(() => {})
  }
}

// HTTP

async function readJson(response, what) {
  let data = {}
  try { data = await response.json() } catch { /* keep the status */ }
  if (!response.ok) {
    const error = new Error(`${what}: ${data.error_description ?? data.error ?? data.message ?? `HTTP ${response.status}`}`)
    error.status = response.status
    throw error
  }
  return data
}

export const tokenRequest = async (endpoint, params) => readJson(await fetch(endpoint, {
  method: 'POST',
  headers: { 'Content-Type': 'application/x-www-form-urlencoded', Accept: 'application/json' },
  body: new URLSearchParams(Object.entries(params).filter(([, value]) => value)), // never an empty param
}), 'token request')

export async function discover(origin) {
  const meta = await readJson(await fetch(new URL('/.well-known/oauth-authorization-server', origin)), `OAuth discovery at ${origin}`)
  for (const key of ['authorization_endpoint', 'token_endpoint']) {
    if (!meta[key]) throw new Error(`OAuth discovery at ${origin}: ${key} is missing`)
  }
  for (const key of ['issuer', 'authorization_endpoint', 'token_endpoint', 'registration_endpoint']) {
    if (meta[key]) trustedOrigin(origin, meta[key])
  }
  return meta
}

// Zapp cloud and staging answer on an API host and name their web host. Any other server may only name itself:
// the sign-in is sent to the server, so one that names another site's sign-in would receive that account's token.
const PAIRS = {
  'https://app.usezapp.app': ['https://usezapp.app'],
  'https://api.usezapp.app': ['https://usezapp.app', 'https://app.usezapp.app'],
  'https://api.7rfq6.usezapp.app': ['https://7rfq6.usezapp.app'],
}
const isLoopback = (url) => ['localhost', '127.0.0.1'].includes(url.hostname)

export function trustedOrigin(server, value) {
  const base = new URL(server)
  const target = new URL(value)
  if (base.origin === target.origin || (isLoopback(base) && isLoopback(target)) || PAIRS[base.origin]?.includes(target.origin)) return value
  throw new Error(`${base.origin} sends sign-in to ${target.origin}, which is not its own address.`)
}

export const serverBase = (value) => {
  const url = new URL(value)
  if (!['https:', 'http:'].includes(url.protocol) || url.username || url.password || url.search || url.hash) {
    throw new Error('Use a Zapp server URL without credentials, query or fragment.')
  }
  return `${url.origin}${url.pathname.replace(/\/+$/, '')}`
}

const serverPath = (base, path) => `${base.replace(/\/+$/, '')}/${path.replace(/^\/+/, '')}`

export async function listWorkspaces({ url, token }) {
  const data = await readJson(await fetch(serverPath(url, '/api/v1/workspaces'), { headers: { Authorization: `Bearer ${token}` }, redirect: 'error' }), 'workspaces')
  return data.items ?? []
}

function stored(origin, tokens, previous = {}) {
  return {
    ...previous, origin, access_token: tokens.access_token,
    refresh_token: tokens.refresh_token ?? previous.refresh_token,
    expires_at: Date.now() + (Number(tokens.expires_in) || 3600) * 1000,
  }
}

// Login

// No shell: `cmd /c start` would run whatever follows an unescaped metacharacter in a server-provided link.
export function browserCommand(url, platform = process.platform) {
  if (!/^https?:$/.test(new URL(url).protocol)) throw new Error('Only http(s) links are opened in the browser.')
  return platform === 'darwin' ? ['open', url]
    : platform === 'win32' ? ['rundll32', 'url.dll,FileProtocolHandler', url] : ['xdg-open', url]
}

function openBrowser(url) {
  const [command, ...args] = browserCommand(url)
  spawn(command, args, { stdio: 'ignore', detached: true }).on('error', () => {}).unref()
}

// Listens only on IPv4 loopback. The sign-in page moves the browser to this local page with a
// short-lived session in the URL fragment; this page removes it from history before POSTing it back.
function extensionLoopback(state, timeoutMs) {
  let settle
  let done = false
  const result = new Promise((resolve, reject) => (settle = { resolve, reject }))
  const server = createServer(async (request, response) => {
    const url = new URL(request.url, 'http://127.0.0.1')
    if (url.pathname !== '/callback') {
      response.writeHead(404).end()
      return
    }
    if (request.method === 'GET' && !done) {
      response.writeHead(200, {
        'Content-Type': 'text/html; charset=utf-8',
        'Cache-Control': 'no-store',
        'Content-Security-Policy': "default-src 'none'; script-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; form-action 'none'",
        'Referrer-Policy': 'no-referrer',
        'X-Content-Type-Options': 'nosniff',
      }).end(`<!doctype html><meta charset="utf-8"><title>Zapp sign-in</title><p>Finishing sign-in…</p><script>
        const payload = Object.fromEntries(new URLSearchParams(location.hash.slice(1)));
        history.replaceState(null, '', location.pathname);
        fetch('/callback', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(payload), cache: 'no-store' })
          .then(response => { document.querySelector('p').textContent = response.ok ? 'Signed in to Zapp. You can close this tab.' : 'Sign-in failed. Return to the terminal for details.'; })
          .catch(() => { document.querySelector('p').textContent = 'Sign-in failed. Return to the terminal for details.'; });
      </script>`)
      return
    }
    if (request.method !== 'POST' || done) {
      response.writeHead(done ? 410 : 405).end()
      return
    }
    let raw = ''
    for await (const chunk of request) {
      raw += chunk
      if (raw.length > 4096) {
        response.writeHead(413).end()
        return
      }
    }
    let session
    try { session = JSON.parse(raw) } catch {
      response.writeHead(400).end()
      return
    }
    const expiresAt = typeof session.expiresAt === 'string' ? Date.parse(session.expiresAt) : NaN
    if (session.state !== state || typeof session.token !== 'string' || !session.token || session.token.length > 512 ||
        typeof session.userId !== 'string' || !session.userId || session.userId.length > 80 || !Number.isFinite(expiresAt) || expiresAt <= Date.now()) {
      response.writeHead(400).end()
      return
    }
    done = true
    response.writeHead(200, { 'Content-Type': 'text/plain; charset=utf-8', 'Cache-Control': 'no-store' }).end('Signed in. Return to the terminal.')
    settle({ token: session.token, userId: session.userId, expiresAt })
  })
  const timer = setTimeout(() => settle.reject(new Error('timed out waiting for sign-in from the Zapp login page')), timeoutMs)
  const callback = new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve(`http://127.0.0.1:${server.address().port}/callback`)))
  const close = () => { clearTimeout(timer); server.close(); server.closeAllConnections() }
  return { callback, result, close }
}

async function loginThroughWeb(base, { workspace, open, choose, log, timeoutMs }) {
  const config = await readJson(await fetch(serverPath(base, '/api/v1/config'), { redirect: 'error' }), 'Zapp server config')
  const web = trustedOrigin(base, serverBase(config.webOrigin))
  const state = randomString(16)
  const receiver = extensionLoopback(state, timeoutMs)
  try {
    const callback = await receiver.callback
    const target = new URL(serverPath(web, '/login'))
    target.searchParams.set('ref', 'cli')
    target.searchParams.set('state', state)
    target.searchParams.set('mcp_callback', callback)
    log(`Opening the Zapp sign-in page. If it does not open, visit:\n${target.href}`)
    open(target.href)
    const session = await receiver.result
    const sessionResponse = await readJson(await fetch(serverPath(base, '/api/v1/session'), {
      headers: { Authorization: `Bearer ${session.token}` }, redirect: 'error',
    }), 'Zapp session')
    if (sessionResponse.user?.id !== session.userId) throw new Error('The sign-in response did not match your Zapp account.')
    const items = await listWorkspaces({ url: base, token: session.token })
    if (!items.length) throw new Error('your account has no workspace')
    const picked = workspace ? pickWorkspace(items, workspace)
      : items.find((item) => item.id === sessionResponse.workspaceId) ?? (items.length === 1 ? items[0] : await choose(items))
    const previous = await loadCredentials()
    const credentials = {
      ...previous, origin: base, access_token: session.token, expires_at: session.expiresAt,
      workspace: { id: picked.id, name: picked.name },
    }
    await saveCredentials(credentials)
    return credentials
  } finally {
    receiver.close()
  }
}

// Listens on a free loopback port for the redirect. `code` resolves with the authorization code.
function loopback(state, timeoutMs) {
  let settle
  let done = false
  const code = new Promise((resolve, reject) => (settle = { resolve, reject }))
  const server = createServer((request, response) => {
    const url = new URL(request.url, 'http://127.0.0.1')
    // Only a request carrying our state counts; anything else (strays, probes) is ignored and does not end the login.
    if (done || url.pathname !== '/callback' || url.searchParams.get('state') !== state) {
      response.statusCode = done ? 410 : 400
      return response.end()
    }
    done = true
    const problem = url.searchParams.get('error')
      ? `sign-in was refused: ${url.searchParams.get('error_description') ?? url.searchParams.get('error')}`
      : !url.searchParams.get('code') ? 'sign-in returned no code' : null
    response.statusCode = problem ? 400 : 200
    response.setHeader('Content-Type', 'text/html; charset=utf-8')
    response.end(`<!doctype html><title>Zapp</title><p>${problem ? 'Sign-in failed. You can close this tab.' : 'Signed in to Zapp. You can close this tab.'}</p>`, () => {
      server.close()
      server.closeAllConnections()
    })
    if (problem) settle.reject(new Error(problem))
    else settle.resolve(url.searchParams.get('code'))
  })
  const timer = setTimeout(() => settle.reject(new Error('timed out waiting for sign-in')), timeoutMs)
  const ready = new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve(`http://127.0.0.1:${server.address().port}/callback`)))
  const close = () => { clearTimeout(timer); server.close(); server.closeAllConnections() }
  return { redirectUri: ready, code, close }
}

async function promptWorkspace(items) {
  if (!process.stdin.isTTY) throw new Error(`several workspaces (${items.map((item) => item.id).join(', ')}): pass --workspace <id>`)
  const rl = createInterface({ input: process.stdin, output: process.stderr })
  try {
    items.forEach((item, index) => process.stderr.write(`  ${index + 1}. ${item.name} (${item.id})\n`))
    for (;;) {
      const answer = (await rl.question(`Workspace [1-${items.length}] (1): `)).trim() || '1'
      const picked = items[Number(answer) - 1] ?? items.find((item) => item.id === answer)
      if (picked) return picked
    }
  } finally {
    rl.close()
  }
}

export function pickWorkspace(items, id) {
  const found = items.find((item) => item.id === id)
  if (!found) throw new Error(`no workspace ${id}; yours: ${items.map((item) => item.id).join(', ') || 'none'}`)
  return found
}

// Signs in through the browser and stores the credentials. `open`, `choose` and `log` are injectable for tests.
export async function login({ url = DEFAULT_URL, workspace, open = openBrowser, choose = promptWorkspace, log = (line) => console.error(line), timeoutMs = LOGIN_TIMEOUT_MS } = {}) {
  const base = serverBase(url)
  const previous = await loadCredentials()
  let meta
  try {
    meta = await discover(new URL(base).origin)  } catch (error) {
    if (error.status !== 404) throw error
    return loginThroughWeb(base, { workspace, open, choose, log, timeoutMs })
  }
  const { verifier, challenge } = pkce()
  const state = randomString(16)
  const receiver = loopback(state, timeoutMs)
  try {
    const redirectUri = await receiver.redirectUri
    let clientId = previous.clients?.[base]
    if (!clientId) {
      if (!meta.registration_endpoint) throw new Error(`${base} does not allow client registration`)
      const registered = await readJson(await fetch(meta.registration_endpoint, {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ client_name: 'zapp-playwright', redirect_uris: [redirectUri] }),
      }), 'client registration')
      clientId = registered.client_id
      if (!clientId) throw new Error('client registration returned no client_id')
    }
    const target = authorizeUrl(meta.authorization_endpoint, { clientId, redirectUri, challenge, state })
    log(`Opening the browser to sign in to Zapp. If it does not open, visit:\n${target}`)
    open(target)
    const code = await receiver.code
    const tokens = await tokenRequest(meta.token_endpoint, {
      grant_type: 'authorization_code', code, redirect_uri: redirectUri, client_id: clientId, code_verifier: verifier,
    })
    if (!tokens.access_token) throw new Error('token request: no access_token in the response')
    const items = await listWorkspaces({ url: base, token: tokens.access_token })
    if (!items.length) throw new Error('your account has no workspace')
    const picked = workspace ? pickWorkspace(items, workspace) : items.length === 1 ? items[0] : await choose(items)
    const credentials = {
      ...stored(base, tokens), token_endpoint: meta.token_endpoint, workspace: { id: picked.id, name: picked.name },
      ...(tokens.email ? { email: tokens.email } : {}), clients: { ...previous.clients, [base]: clientId },
    }
    await saveCredentials(credentials)
    return credentials
  } finally {
    receiver.close()
  }
}

export async function logout() {
  const { clients } = await loadCredentials()
  await saveCredentials({ clients: clients ?? {} })
}

export async function setWorkspace(id) {
  const credentials = await fresh()
  if (!credentials) throw new Error(`Not signed in. ${LOGIN_HINT}.`)
  const items = await listWorkspaces({ url: credentials.origin, token: credentials.access_token })
  if (!id) return { items, current: credentials.workspace?.id }
  const picked = pickWorkspace(items, id)
  await saveCredentials({ ...credentials, workspace: { id: picked.id, name: picked.name } })
  return { items, current: picked.id }
}

// The stored credentials with a valid access token, refreshed (and saved) when it is about to expire. Null when
// nobody has signed in.
export async function fresh() {
  const credentials = await loadCredentials()
  if (!credentials.access_token) return null
  const valid = (value) => value.access_token && value.expires_at - REFRESH_MARGIN_MS > Date.now()
  if (valid(credentials)) return credentials
  return withLock(async () => {
    // Another process may have refreshed while we waited for the lock.
    const current = await loadCredentials()
    if (!current.access_token) return null
    if (valid(current)) return current
    if (!current.refresh_token || !current.token_endpoint || !current.clients?.[current.origin]) {
      throw new Error(`Your Zapp session expired. ${LOGIN_HINT} again.`)
    }
    try {
      // A login saved before this check may name another site; the refresh token must not go there.
      trustedOrigin(current.origin, current.token_endpoint)
      const tokens = await tokenRequest(current.token_endpoint, {
        grant_type: 'refresh_token', refresh_token: current.refresh_token, client_id: current.clients[current.origin],
      })
      const renewed = stored(current.origin, tokens, current)
      await saveCredentials(renewed)
      return renewed
    } catch (error) {
      // A rotated refresh token is rejected (invalid_grant) when someone else used it first; look once more.
      const again = await loadCredentials()
      if (valid(again)) return again
      throw new Error(`Your Zapp session expired (${error.message}). ${LOGIN_HINT} again.`)
    }
  })
}

// What uploads use: { url, token, workspace }. Options and environment variables (ZAPP_URL, ZAPP_TOKEN,
// ZAPP_WORKSPACE) override the stored sign-in; with a token from them the stored sign-in is not used at all.
// Missing parts come back undefined, so the caller can say what is missing.
export async function resolveConfig(options = {}) {
  const env = process.env
  const url = options.url ?? env.ZAPP_URL
  const workspace = options.workspace ?? env.ZAPP_WORKSPACE
  const token = options.token ?? env.ZAPP_TOKEN
  if (token) return { url, token, workspace }
  const credentials = await fresh()
  // Never send the stored token to a server the caller did not sign in to.
  if (!credentials || (url && serverBase(url) !== credentials.origin)) return { url, workspace }
  return { url: credentials.origin, token: credentials.access_token, workspace: workspace ?? credentials.workspace?.id }
}

export function requireConfig(config) {
  if (!config.url || !config.token || !config.workspace) {
    throw new Error(`Not signed in to Zapp. ${LOGIN_HINT} (or set ZAPP_URL, ZAPP_TOKEN and ZAPP_WORKSPACE). In an agent, call the zapp-playwright \`login\` tool.`)
  }
  return config
}
