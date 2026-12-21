const PAGE_SIZE = 250
const MAX_PAGES = 40
const BODY_CHARS = 4000

const PRIVATE = 'This report is not readable without signing in. Only public or link-shared reports can be read here.'

export function parseReportLink(value) {
  let url
  try { url = new URL(value) } catch { throw new Error(`${value} is not a valid absolute URL`) }
  const local = ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname)
  if (url.protocol !== 'https:' && !(url.protocol === 'http:' && local)) throw new Error('A report link must be an https URL.')
  const match = url.pathname.match(/\/s\/([A-Za-z0-9]+)\/?$/)
  if (!match) throw new Error('This is not a Zapp report link; it should end in /s/<id>.')
  const shareToken = new URLSearchParams(url.hash.replace(/^#/, '')).get('share') || undefined
  return { base: `${url.origin}/api/v1`, id: match[1], shareToken }
}

async function get({ base, id, shareToken }, path, fetchImpl = fetch) {
  const headers = { Accept: 'application/json' }
  if (shareToken) headers['X-Zapp-Share-Token'] = shareToken
  const response = await fetchImpl(`${base}/reports/${encodeURIComponent(id)}${path}`, { headers, redirect: 'error' })
  if (response.status === 401 || response.status === 403 || response.status === 404) throw new Error(PRIVATE)
  if (!response.ok) throw new Error(`The report API answered HTTP ${response.status}.`)
  return response.json()
}

const query = (params) => {
  const search = new URLSearchParams(Object.entries(params).filter(([, value]) => value !== undefined && value !== ''))
  return search.size ? `?${search}` : ''
}

export const isFailedRequest = (data) => {
  const status = data?.status ?? data?.statusCode
  const answered = typeof status === 'number' && status < 400
  return (data?.failed === true && !answered) || (typeof status === 'number' && status >= 400)
}

async function scan(link, { category, search, keep, limit }, fetchImpl) {
  const items = []
  let cursor
  let pages = 0
  let summary = null
  do {
    const page = await get(link, `/events${query({ category, search, limit: PAGE_SIZE, cursor })}`, fetchImpl)
    summary ??= page.summary
    for (const item of page.items) if (keep(item) && items.length < limit) items.push(item)
    cursor = items.length < limit ? page.nextCursor : null
    pages++
  } while (cursor && pages < MAX_PAGES)
  return { items, truncated: Boolean(cursor), summary }
}

const clock = (offsetMs) => {
  const seconds = Math.floor(offsetMs / 1000)
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`
}

export async function getReport(url, fetchImpl) {
  const link = parseReportLink(url)
  const report = await get(link, '', fetchImpl)
  const page = await get(link, `/events${query({ category: 'action', limit: 1 })}`, fetchImpl).catch(() => null)
  const summary = page?.summary ?? null
  return {
    id: report.id, title: report.title, description: report.description, createdAt: report.createdAt, visibility: report.visibility,
    reporter: report.reporter, environment: report.environment, preRollMs: report.preRollMs ?? 0, debuggerStatus: report.debuggerStatus,
    diagnosis: summary && {
      consoleErrors: summary.consoleErrors, failedRequests: summary.failedRequests,
      firstError: summary.firstError, failedStep: summary.failedStep, lastAction: summary.lastAction,
      failures: summary.failures?.map((failure) => ({ ...failure, at: clock(failure.offsetMs) })),
    },
  }
}

export async function getActions(url, { limit = 100 } = {}, fetchImpl) {
  const { items, truncated } = await scan(parseReportLink(url), { category: 'action', keep: () => true, limit }, fetchImpl)
  return { count: items.length, truncated, actions: items.map(({ id, offsetMs, data }) => ({ id, at: clock(offsetMs), offsetMs, label: data?.targetLabel, type: data?.type, failed: data?.failed, message: data?.message, durationMs: data?.durationMs })) }
}

export async function getConsoleLogs(url, { level, search, limit = 100 } = {}, fetchImpl) {
  const keep = (item) => !level || item.data?.level === level
  const { items, truncated } = await scan(parseReportLink(url), { category: 'console', search, keep, limit }, fetchImpl)
  return { count: items.length, truncated, logs: items.map(({ id, offsetMs, data }) => ({ id, at: clock(offsetMs), offsetMs, level: data?.level, message: data?.message })) }
}

export async function getNetworkRequests(url, { failedOnly, search, limit = 100 } = {}, fetchImpl) {
  const keep = (item) => !failedOnly || isFailedRequest(item.data)
  const { items, truncated, summary } = await scan(parseReportLink(url), { category: 'network', search, keep, limit }, fetchImpl)
  return {
    count: items.length, truncated, failedRequestsInReport: summary?.failedRequests,
    requests: items.map(({ id, offsetMs, data }) => ({ id, at: clock(offsetMs), offsetMs, method: data?.method, status: data?.status ?? (data?.failed ? 'failed' : undefined), url: data?.url, resourceType: data?.resourceType, durationMs: data?.durationMs })),
  }
}

const trimBody = (body) => {
  if (!body || body.state !== 'captured') return body
  const text = typeof body.value === 'string' ? body.value : JSON.stringify(body.value)
  return text.length > BODY_CHARS ? { ...body, value: `${text.slice(0, BODY_CHARS)}… (trimmed)` } : body
}

export async function getNetworkRequest(url, { requestId }, fetchImpl) {
  const link = parseReportLink(url)
  const id = requestId.includes(':') ? requestId : `${link.id}:${requestId}`
  const { event, details } = await get(link, `/network/${encodeURIComponent(id)}`, fetchImpl)
  return {
    id: event.id, at: clock(event.offsetMs), ...event.data,
    request: details?.request && { ...details.request, body: trimBody(details.request.body) },
    response: details?.response && { ...details.response, body: trimBody(details.response.body) },
    timing: details?.timing,
  }
}
