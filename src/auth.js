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

export const DEFAULT_URL = 'https://usezapp.app'
export const SCOPE = 'capture mcp'
export const LOGIN_HINT = 'Run `npx @zapp/playwright login` first'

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
  if (!response.ok) throw new Error(`${what}: ${data.error_description ?? data.error ?? data.message ?? `HTTP ${response.status}`}`)
  return data
}

const tokenRequest = async (endpoint, params) => readJson(await fetch(endpoint, {
  method: 'POST',
  headers: { 'Content-Type': 'application/x-www-form-urlencoded', Accept: 'application/json' },
  body: new URLSearchParams(Object.entries(params).filter(([, value]) => value)), // never an empty param
}), 'token request')

export async function discover(origin) {
  const meta = await readJson(await fetch(new URL('/.well-known/oauth-authorization-server', origin)), `OAuth discovery at ${origin}`)
  for (const key of ['authorization_endpoint', 'token_endpoint']) {
    if (!meta[key]) throw new Error(`OAuth discovery at ${origin}: ${key} is missing`)
  }
  return meta
}

export async function listWorkspaces({ url, token }) {
  const data = await readJson(await fetch(new URL('/api/v1/workspaces', url), { headers: { Authorization: `Bearer ${token}` } }), 'workspaces')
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

function openBrowser(url) {
  const [command, ...args] = process.platform === 'darwin' ? ['open', url]
    : process.platform === 'win32' ? ['cmd', '/c', 'start', '', url.replace(/&/g, '^&')] : ['xdg-open', url]
  spawn(command, args, { stdio: 'ignore', detached: true }).on('error', () => {}).unref()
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
  const origin = new URL(url).origin
  const meta = await discover(origin)
  const previous = await loadCredentials()
  const { verifier, challenge } = pkce()
  const state = randomString(16)
  const receiver = loopback(state, timeoutMs)
  try {
    const redirectUri = await receiver.redirectUri
    let clientId = previous.clients?.[origin]
    if (!clientId) {
      if (!meta.registration_endpoint) throw new Error(`${origin} does not allow client registration`)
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
    const items = await listWorkspaces({ url: origin, token: tokens.access_token })
    if (!items.length) throw new Error('your account has no workspace')
    const picked = workspace ? pickWorkspace(items, workspace) : items.length === 1 ? items[0] : await choose(items)
    const credentials = {
      ...stored(origin, tokens), token_endpoint: meta.token_endpoint, workspace: { id: picked.id, name: picked.name },
      ...(tokens.email ? { email: tokens.email } : {}), clients: { ...previous.clients, [origin]: clientId },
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
  if (!credentials || (url && new URL(url).origin !== credentials.origin)) return { url, workspace }
  return { url: credentials.origin, token: credentials.access_token, workspace: workspace ?? credentials.workspace?.id }
}

export function requireConfig(config) {
  if (!config.url || !config.token || !config.workspace) {
    throw new Error(`Not signed in to Zapp. ${LOGIN_HINT} (or set ZAPP_URL, ZAPP_TOKEN and ZAPP_WORKSPACE).`)
  }
  return config
}
