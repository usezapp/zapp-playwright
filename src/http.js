// The MCP server over HTTP on 127.0.0.1, so an agent can sign in from its own MCP screen (Claude Code: /mcp, "Needs Auth").
//
// Toward the agent this is an OAuth 2.1 authorization server (metadata, dynamic client registration, authorize,
// token; PKCE S256, public clients) that only forwards: /authorize sends the browser to Zapp's own sign-in, /callback
// trades Zapp's code for Zapp's tokens, /token hands those tokens to the agent. The access token is the Zapp token, so
// every /mcp call carries it and the upload uses it; nothing is stored on disk. State is in memory: after a restart the
// agent registers and signs in again.

import { createHash } from 'node:crypto'
import { createServer } from 'node:http'
import { DEFAULT_URL, authorizeUrl, discover, listWorkspaces, pkce, randomString, serverBase, tokenRequest } from './auth.js'
import { createMcp } from './mcp.js'

export const DEFAULT_PORT = 7357
const PENDING_MS = 10 * 60_000
const TOKEN_CHECK_MS = 60_000
const isLoopbackUri = (value) => {
  try {
    const url = new URL(value)
    return url.protocol === 'http:' && ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname)
  } catch { return false }
}

export async function startHttp({ port = DEFAULT_PORT, url = DEFAULT_URL, workspace = process.env.ZAPP_WORKSPACE, log = console.error } = {}) {
  const base = serverBase(url)
  const upstream = await discover(new URL(base).origin)
  const clients = new Map() // client_id -> redirect_uris the agent registered
  const pending = new Map() // Zapp state -> the agent's authorize request, and our PKCE verifier toward Zapp
  const codes = new Map() // our code -> the Zapp tokens it is worth
  const verified = new Map() // access token -> { workspace, until }
  let zappClient // our own client at Zapp, registered on first use
  let latest // what the one running session uploads with: the last verified { url, token, workspace }
  const mcp = createMcp({ getConfig: async () => latest ?? {} })
  let origin

  const text = (response, status, body, headers = {}) => { response.writeHead(status, { 'Cache-Control': 'no-store', ...headers }).end(body) }
  const json = (response, status, value, headers = {}) => text(response, status, JSON.stringify(value), { 'Content-Type': 'application/json', ...headers })
  const oauthError = (response, error, description, status = 400) => json(response, status, { error, error_description: description })
  const expire = (map) => { for (const [key, value] of map) if (value.until < Date.now()) map.delete(key) }
  const readBody = async (request) => {
    let raw = ''
    for await (const chunk of request) { raw += chunk; if (raw.length > 1_000_000) throw new Error('body too large') }
    return raw
  }

  async function registerAtZapp() {
    if (zappClient) return zappClient
    if (!upstream.registration_endpoint) throw new Error(`${base} does not allow client registration`)
    const response = await fetch(upstream.registration_endpoint, {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ client_name: 'zapp-playwright', redirect_uris: [`${origin}/callback`] }),
    })
    const data = await response.json().catch(() => ({}))
    if (!response.ok || !data.client_id) throw new Error(`client registration: ${data.error_description ?? `HTTP ${response.status}`}`)
    return (zappClient = data.client_id)
  }

  const routes = {
    'GET /.well-known/oauth-protected-resource': (_request, response) => json(response, 200, {
      resource: `${origin}/mcp`, authorization_servers: [origin], bearer_methods_supported: ['header'], scopes_supported: ['capture', 'mcp'],
    }),
    'GET /.well-known/oauth-authorization-server': (_request, response) => json(response, 200, {
      issuer: origin, authorization_endpoint: `${origin}/authorize`, token_endpoint: `${origin}/token`, registration_endpoint: `${origin}/register`,
      response_types_supported: ['code'], grant_types_supported: ['authorization_code', 'refresh_token'],
      code_challenge_methods_supported: ['S256'], token_endpoint_auth_methods_supported: ['none'], scopes_supported: ['capture', 'mcp'],
    }),

    async 'POST /register'(request, response) {
      let body
      try { body = JSON.parse(await readBody(request)) } catch { return oauthError(response, 'invalid_client_metadata', 'Send JSON.') }
      const uris = body.redirect_uris
      if (!Array.isArray(uris) || !uris.length || uris.length > 10 || !uris.every((uri) => typeof uri === 'string' && isLoopbackUri(uri))) {
        return oauthError(response, 'invalid_redirect_uri', 'Redirect URIs must be http loopback URLs.')
      }
      const clientId = `zl_${randomString(16)}`
      clients.set(clientId, uris)
      return json(response, 201, {
        client_id: clientId, client_name: String(body.client_name ?? ''), redirect_uris: uris, token_endpoint_auth_method: 'none',
        grant_types: ['authorization_code', 'refresh_token'], response_types: ['code'],
      })
    },

    async 'GET /authorize'(request, response, query) {
      const redirect = query.get('redirect_uri')
      if (!clients.get(query.get('client_id'))?.includes(redirect)) return text(response, 400, 'Unknown client or redirect URI. Start the sign-in again from the agent.')
      const back = (error, description) => {
        const target = new URL(redirect)
        target.searchParams.set('error', error)
        target.searchParams.set('error_description', description)
        if (query.get('state')) target.searchParams.set('state', query.get('state'))
        response.writeHead(302, { Location: target.href, 'Cache-Control': 'no-store' }).end()
      }
      if (query.get('response_type') !== 'code' || query.get('code_challenge_method') !== 'S256' || !query.get('code_challenge')) return back('invalid_request', 'Use the code flow with PKCE S256.')
      let clientId
      try { clientId = await registerAtZapp() } catch (error) { return back('server_error', error.message) }
      expire(pending)
      const { verifier, challenge } = pkce()
      const state = randomString(16)
      pending.set(state, {
        until: Date.now() + PENDING_MS, verifier, clientId: query.get('client_id'), redirect,
        challenge: query.get('code_challenge'), state: query.get('state'),
      })
      response.writeHead(302, {
        Location: authorizeUrl(upstream.authorization_endpoint, { clientId, redirectUri: `${origin}/callback`, challenge, state }), 'Cache-Control': 'no-store',
      }).end()
    },

    async 'GET /callback'(_request, response, query) {
      expire(pending)
      const entry = pending.get(query.get('state'))
      if (!entry) return text(response, 400, 'This sign-in is unknown or expired. Start it again from the agent.')
      pending.delete(query.get('state'))
      const target = new URL(entry.redirect)
      if (entry.state) target.searchParams.set('state', entry.state)
      try {
        if (query.get('error') || !query.get('code')) throw new Error(query.get('error_description') ?? query.get('error') ?? 'no code from Zapp')
        const tokens = await tokenRequest(upstream.token_endpoint, {
          grant_type: 'authorization_code', code: query.get('code'), redirect_uri: `${origin}/callback`, client_id: zappClient, code_verifier: entry.verifier,
        })
        if (!tokens.access_token) throw new Error('Zapp returned no access token')
        const code = randomString(24)
        codes.set(code, { until: Date.now() + PENDING_MS, tokens, clientId: entry.clientId, redirect: entry.redirect, challenge: entry.challenge })
        target.searchParams.set('code', code)
      } catch (error) {
        target.searchParams.set('error', 'access_denied')
        target.searchParams.set('error_description', error.message)
      }
      response.writeHead(302, { Location: target.href, 'Cache-Control': 'no-store' }).end()
    },

    async 'POST /token'(request, response) {
      const params = new URLSearchParams(await readBody(request))
      if (!clients.has(params.get('client_id'))) return oauthError(response, 'invalid_client', 'Unknown client.')
      try {
        if (params.get('grant_type') === 'refresh_token') {
          if (!zappClient) return oauthError(response, 'invalid_grant', 'The server restarted: sign in again.')
          return json(response, 200, await tokenRequest(upstream.token_endpoint, { grant_type: 'refresh_token', refresh_token: params.get('refresh_token'), client_id: zappClient }))
        }
        expire(codes)
        const entry = codes.get(params.get('code'))
        codes.delete(params.get('code')) // one use
        const challenge = createHash('sha256').update(params.get('code_verifier') ?? '').digest('base64url')
        if (params.get('grant_type') !== 'authorization_code' || !entry || entry.clientId !== params.get('client_id') || entry.redirect !== params.get('redirect_uri') || entry.challenge !== challenge) {
          return oauthError(response, 'invalid_grant', 'The code is invalid, used or expired.')
        }
        return json(response, 200, { ...entry.tokens, token_type: 'Bearer' })
      } catch (error) {
        return oauthError(response, error.status === 400 ? 'invalid_grant' : 'server_error', error.message)
      }
    },

    async 'POST /mcp'(request, response) {
      const challenge = { 'WWW-Authenticate': `Bearer realm="zapp-playwright", resource_metadata="${origin}/.well-known/oauth-protected-resource"` }
      const token = /^Bearer (.+)$/i.exec(request.headers.authorization ?? '')?.[1]
      if (!token) return text(response, 401, '', challenge)
      let known = verified.get(token)
      if (!known || known.until < Date.now()) {
        try {
          const items = await listWorkspaces({ url: base, token })
          const picked = items.find((item) => item.id === workspace) ?? items[0]
          if (!picked) return text(response, 403, 'Your Zapp account has no workspace.')
          known = { workspace: picked.id, until: Date.now() + TOKEN_CHECK_MS }
          verified.set(token, known)
        } catch (error) {
          if (error.status === 401 || error.status === 403) return text(response, 401, '', challenge)
          return text(response, 502, error.message)
        }
      }
      latest = { url: base, token, workspace: known.workspace }
      let message
      try { message = JSON.parse(await readBody(request)) } catch { return json(response, 400, { jsonrpc: '2.0', id: null, error: { code: -32700, message: 'Parse error' } }) }
      const reply = await mcp.handle(message)
      return reply ? json(response, 200, reply) : text(response, 202, '')
    },
  }

  const server = createServer(async (request, response) => {
    try {
      // Only this machine may talk to it: no other Host (DNS rebinding) and no browser page from another origin.
      const host = request.headers.host ?? ''
      if (!['127.0.0.1', 'localhost'].some((name) => host === `${name}:${server.address().port}`) || (request.headers.origin && !isLoopbackUri(request.headers.origin))) {
        return text(response, 403, 'Forbidden')
      }
      const url = new URL(request.url, origin)
      const route = routes[`${request.method} ${url.pathname}`]
      if (!route) return text(response, url.pathname === '/mcp' ? 405 : 404, '', url.pathname === '/mcp' ? { Allow: 'POST' } : {})
      await route(request, response, url.searchParams)
    } catch (error) {
      log(`zapp-playwright: ${request.method} ${request.url}: ${error.message}`)
      if (!response.headersSent) text(response, 500, 'Internal error')
    }
  })
  await new Promise((resolve, reject) => { server.once('error', reject); server.listen(port, '127.0.0.1', resolve) })
  origin = `http://127.0.0.1:${server.address().port}`
  log(`zapp-playwright MCP on ${origin}/mcp (sign-in through ${base})`)
  return { origin, close: async () => { server.close(); server.closeAllConnections(); await mcp.close() } }
}
