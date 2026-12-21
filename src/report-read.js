const ANONYMOUS_PAGE = 250
const HOSTED_PAGE = 100
const MAX_PAGES = 40
const BODY_CHARS = 4000

const PRIVATE = 'This report is not readable without signing in. Call login (or run `bunx @usezapp/playwright login`), then try again.'
const SIGN_IN = 'This needs a sign-in. Call login (or run `bunx @usezapp/playwright login`), then try again.'

export function parseReportLink(value) {
  let url
  try { url = new URL(value) } catch { throw new Error(`${value} is not a valid absolute URL`) }
  const local = ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname)
  if (url.protocol !== 'https:' && !(url.protocol === 'http:' && local)) throw new Error('A report link must be an https URL.')
  const match = url.pathname.match(/\/s\/([A-Za-z0-9]+)\/?$/)
  if (!match) throw new Error('This is not a Zapp report link; it should end in /s/<id>.')
  const shareToken = new URLSearchParams(url.hash.replace(/^#/, '')).get('share') || undefined
  return { origin: url.origin, id: match[1], shareToken }
}

export const isFailedRequest = (data) => {
  const status = data?.status ?? data?.statusCode
  const answered = typeof status === 'number' && status < 400
  return (data?.failed === true && !answered) || (typeof status === 'number' && status >= 400)
}

const query = (params) => {
  const search = new URLSearchParams(Object.entries(params).filter(([, value]) => value !== undefined && value !== ''))
  return search.size ? `?${search}` : ''
}

const clock = (offsetMs) => {
  const seconds = Math.floor(offsetMs / 1000)
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`
}

const trimBody = (body) => {
  if (!body || body.state !== 'captured') return body
  const text = typeof body.value === 'string' ? body.value : JSON.stringify(body.value)
  return text.length > BODY_CHARS ? { ...body, value: `${text.slice(0, BODY_CHARS)}… (trimmed)` } : body
}

function anonymousSource({ origin, id, shareToken }, fetchImpl) {
  const get = async (path) => {
    const headers = { Accept: 'application/json' }
    if (shareToken) headers['X-Zapp-Share-Token'] = shareToken
    const response = await fetchImpl(`${origin}/api/v1/reports/${encodeURIComponent(id)}${path}`, { headers, redirect: 'error' })
    if (response.status === 401 || response.status === 403 || response.status === 404) throw new Error(PRIVATE)
    if (!response.ok) throw new Error(`The report API answered HTTP ${response.status}.`)
    return response.json()
  }
  const needsSignIn = async () => { throw new Error(SIGN_IN) }
  return {
    pageSize: ANONYMOUS_PAGE,
    async report() {
      const report = await get('')
      const page = await get(`/events${query({ category: 'action', limit: 1 })}`).catch(() => null)
      return {
        id: report.id, title: report.title, description: report.description, createdAt: report.createdAt, visibility: report.visibility,
        reporter: report.reporter, environment: report.environment, preRollMs: report.preRollMs ?? 0, debuggerStatus: report.debuggerStatus,
        summary: page?.summary ?? null,
      }
    },
    page: ({ category, text, cursor }) => get(`/events${query({ category, search: text, limit: ANONYMOUS_PAGE, cursor })}`),
    request: (requestId) => get(`/network/${encodeURIComponent(requestId.includes(':') ? requestId : `${id}:${requestId}`)}`),
    steps: needsSignIn, chapters: needsSignIn, screens: needsSignIn, screenAt: needsSignIn, comment: needsSignIn,
  }
}

function hostedSource({ id }, { origin, token }, fetchImpl) {
  const call = async (name, args = {}) => {
    const response = await fetchImpl(`${origin}/mcp`, {
      method: 'POST', redirect: 'error',
      headers: { 'Content-Type': 'application/json', Accept: 'application/json', Authorization: `Bearer ${token}` },
      body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: { reportId: id, ...args } } }),
    })
    if (response.status === 401 || response.status === 403) throw new Error(PRIVATE)
    if (!response.ok) throw new Error(`Zapp answered HTTP ${response.status}.`)
    const { result, error } = await response.json()
    if (error) throw new Error(error.message)
    if (result.isError) throw new Error(result.content?.[0]?.text ?? 'The report could not be read.')
    return result.structuredContent
  }
  return {
    pageSize: HOSTED_PAGE,
    report: () => call('get_report'),
    page: ({ category, text, cursor }) => call(category === 'network' ? 'list_network_requests' : 'list_report_events', { limit: HOSTED_PAGE, ...(category && category !== 'network' ? { category } : {}), ...(text ? { text } : {}), ...(cursor ? { cursor } : {}) }),
    request: (requestId) => call('get_network_request', { requestId: requestId.includes(':') ? requestId : `${id}:${requestId}` }),
    steps: () => call('get_user_steps'),
    chapters: () => call('get_report_chapters'),
    screens: () => call('list_screens'),
    screenAt: (atMs) => call('get_screen_at', { atMs }),
    comment: ({ body, offsetMs }) => call('add_comment', { body, ...(offsetMs === undefined ? {} : { offsetMs }) }),
  }
}

export function openReport(url, config, fetchImpl = fetch) {
  const link = parseReportLink(url)
  let sameServer = false
  try { sameServer = Boolean(config?.token) && new URL(config.url).origin === link.origin } catch { /* no usable sign-in */ }
  const source = sameServer ? hostedSource(link, { origin: link.origin, token: config.token }, fetchImpl) : anonymousSource(link, fetchImpl)

  async function scan({ category, text, keep, limit }) {
    const items = []
    let cursor
    let pages = 0
    let summary = null
    do {
      const page = await source.page({ category, text, cursor })
      summary ??= page.summary
      for (const item of page.items) if (keep(item) && items.length < limit) items.push(item)
      cursor = items.length < limit ? page.nextCursor : null
      pages++
    } while (cursor && pages < MAX_PAGES)
    return { items, truncated: Boolean(cursor), summary }
  }

  return {
    signedIn: sameServer,
    async report() {
      const { summary, ...report } = await source.report()
      return {
        ...report,
        diagnosis: summary && {
          consoleErrors: summary.consoleErrors, failedRequests: summary.failedRequests,
          firstError: summary.firstError, failedStep: summary.failedStep, lastAction: summary.lastAction,
          failures: summary.failures?.map((failure) => ({ ...failure, at: clock(failure.offsetMs) })),
        },
      }
    },
    async actions({ limit = 100 } = {}) {
      const { items, truncated } = await scan({ category: 'action', keep: () => true, limit })
      return { count: items.length, truncated, actions: items.map(({ id, offsetMs, data }) => ({ id, at: clock(offsetMs), offsetMs, label: data?.targetLabel, type: data?.type, failed: data?.failed, message: data?.message, durationMs: data?.durationMs })) }
    },
    async consoleLogs({ level, search, limit = 100 } = {}) {
      const { items, truncated } = await scan({ category: 'console', text: search, keep: (item) => !level || item.data?.level === level, limit })
      return { count: items.length, truncated, logs: items.map(({ id, offsetMs, data }) => ({ id, at: clock(offsetMs), offsetMs, level: data?.level, message: data?.message })) }
    },
    async network({ failedOnly, search, limit = 100 } = {}) {
      const { items, truncated, summary } = await scan({ category: 'network', text: search, keep: (item) => !failedOnly || isFailedRequest(item.data), limit })
      return {
        count: items.length, truncated, failedRequestsInReport: summary?.failedRequests,
        requests: items.map(({ id, offsetMs, data }) => ({ id, at: clock(offsetMs), offsetMs, method: data?.method, status: data?.status ?? (data?.failed ? 'failed' : undefined), url: data?.url, resourceType: data?.resourceType, durationMs: data?.durationMs })),
      }
    },
    async request({ requestId }) {
      const { event, details } = await source.request(requestId)
      return {
        id: event.id, at: clock(event.offsetMs), ...event.data,
        request: details?.request && { ...details.request, body: trimBody(details.request.body) },
        response: details?.response && { ...details.response, body: trimBody(details.response.body) },
        timing: details?.timing,
      }
    },
    steps: () => source.steps(),
    chapters: () => source.chapters(),
    screens: () => source.screens(),
    screenAt: ({ atMs }) => source.screenAt(atMs),
    comment: (input) => source.comment(input),
  }
}
