// Redaction before anything leaves the machine. Mirrors the Zapp extension (apps/extension/diagnostics.js);
// the server scrubs again when it normalizes the upload.

// `pass`, `pwd`, `cvv` and `ssn` count only as whole names, so `passed` and `bypass` stay.
const PRIVATE = /authorization|cookie|password|passwd|passphrase|token|secret|api[-_ ]?key|credential|session[-_ ]?id|(^|[-_.[\] ])(pass|pwd|cvv|ssn)($|[-_.[\] ])/i
// Tokens carried in the path: recognisable ones, and long values after a segment that says what they are.
const PATH_TOKEN = /^(z[skr]_|eyJ[\w-]{2,}\.[\w-]{2,}\.[\w-]{2,}$)/
const PATH_PARENT = /^(token|tokens|reset|reset-password|invite|invitations|verify|magic|magic-link|confirm|activate)$/i

const cleanPath = (path) => path.split('/').map((segment, index, all) =>
  PATH_TOKEN.test(segment) || (segment.length >= 16 && PATH_PARENT.test(all[index - 1])) ? '[REDACTED]' : segment).join('/')

export function cleanUrl(value) {
  try {
    const url = new URL(value)
    if (!['http:', 'https:', 'ws:', 'wss:'].includes(url.protocol)) return
    url.username = ''
    url.password = ''
    url.hash = ''
    url.pathname = cleanPath(url.pathname)
    const query = Array.from(url.searchParams, ([name, value]) => [name, PRIVATE.test(name) ? '[REDACTED]' : value])
    url.search = new URLSearchParams(query).toString()
    return url.href.slice(0, 4096)
  } catch {
    return undefined
  }
}

export function cleanText(value, max = 1024) {
  return String(value ?? '').slice(0, max)
    // eslint-disable-next-line no-control-regex
    .replace(/\x1b\[[0-9;]*m/g, '')
    .replace(/\b(?:Bearer|Basic)\s+[^\s,;"']+/gi, '[REDACTED]')
    .replace(/https?:\/\/[^\s"']+/gi, (url) => cleanUrl(url) ?? '[URL omitted]')
    .replace(/\b(authorization|cookie|password|passwd|passphrase|pwd|cvv|ssn|token|secret|api[-_ ]?key)\s*[:=]\s*(?:"[^"]*"|'[^']*'|[^\s,;]+)/gi, '$1=[REDACTED]')
    // `pass` only with `=`: "PASS: 3 tests" is a result, not a password.
    .replace(/\b(pass)\s*=\s*(?:"[^"]*"|'[^']*'|[^\s,;]+)/gi, '$1=[REDACTED]')
}

function cleanJson(value, depth = 0) {
  if (depth > 10) return '[OMITTED]'
  if (Array.isArray(value)) return value.slice(0, 100).map((entry) => cleanJson(entry, depth + 1))
  if (value && typeof value === 'object') {
    return Object.fromEntries(Object.entries(value).slice(0, 100).map(([key, child]) => [
      key.slice(0, 120), PRIVATE.test(key) ? '[REDACTED]' : cleanJson(child, depth + 1),
    ]))
  }
  return typeof value === 'string' ? cleanText(value) : value
}

export function cleanHeaders(input) {
  return Object.entries(input ?? {}).slice(0, 100).map(([name, value]) => ({
    name: name.slice(0, 120), value: PRIVATE.test(name) ? '[REDACTED]' : cleanText(value),
  }))
}

// A request or response body: JSON is kept (redacted), anything else is only described.
export function body(text, base64 = false) {
  if (text == null) return { state: 'unavailable' }
  if (text === '') return { state: 'empty' }
  if (text.length > 32_768) return { state: 'truncated' }
  if (base64) return { state: 'omitted', reason: 'binary' }
  try {
    const value = JSON.parse(text)
    if (value && typeof value === 'object') return { state: 'captured', value: cleanJson(value) }
  } catch {
    // Not JSON: treat as opaque.
  }
  return { state: 'omitted', reason: 'opaque_payload' }
}
