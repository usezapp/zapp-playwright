import { randomUUID } from 'node:crypto'
import { gzipSync } from 'node:zlib'
import { cleanText } from './clean.js'
import { call } from './reporter.js'

export const MAX_STEPS = 100
const TITLE = 200
const TEXT = 1000

export function targetName(where) {
  return where?.name ?? where?.text ?? where?.label ?? where?.testId ?? where?.role ?? where?.selector
}

export function stepTitle(verb, where, extra) {
  const name = targetName(where)
  const subject = name ? ` "${cleanText(name, 80)}"` : ''
  if (verb === 'Select') return `Select "${cleanText(extra ?? '', 60)}" in${subject || ' the list'}`
  return `${verb}${subject}`.slice(0, TITLE)
}

export function pageTitle(url) {
  try {
    const { host, pathname } = new URL(url)
    return `Go to ${host}${pathname === '/' ? '' : pathname}`.slice(0, TITLE)
  } catch {
    return 'Go to a new page'
  }
}

const unit = (value) => Math.round(Math.min(1, Math.max(0, value)) * 1000) / 1000

export function markFrom(box, viewport) {
  if (!box || !viewport?.width || !viewport?.height) return undefined
  const x = (box.x + box.width / 2) / viewport.width
  const y = (box.y + box.height / 2) / viewport.height
  if (!(x >= 0 && x <= 1 && y >= 0 && y <= 1)) return undefined
  return { x: unit(x), y: unit(y) }
}

export function noteSteps(shots) {
  let image = 0
  return shots.map((shot) => {
    const step = { image: shot.png ? image++ : null, text: cleanText(shot.text ?? '', TEXT) }
    if (shot.title) step.title = cleanText(shot.title, TITLE)
    if (shot.mark) step.mark = shot.mark
    return step
  })
}

async function putArtifact(config, id, kind, target, body, contentType) {
  if (target?.method === 'PUT' && /^https:\/\//.test(target.url ?? '')) {
    try {
      const response = await fetch(target.url, { method: 'PUT', headers: target.headers ?? { 'Content-Type': contentType }, body })
      if (response.ok) return
    } catch {
    }
  }
  await call(config, `/api/v1/captures/${id}/upload/${kind}`, { method: 'PUT', headers: { 'Content-Type': contentType }, body })
}

export async function uploadGuide(config, { title, description, environment, shots, events, durationMs }) {
  const pictures = shots.filter((shot) => shot.png)
  if (!pictures.length) throw new Error('A guide needs at least one step with a screenshot.')
  const draft = await call(config, '/api/v1/captures/upload-sessions', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'Idempotency-Key': randomUUID() },
    body: JSON.stringify({
      attachmentType: 'screenshot', captureContentType: 'image/png', hasDebuggerPayload: events.length > 0,
      ...(pictures.length > 1 ? { additionalScreenshotCount: pictures.length - 1 } : {}), title, description, environment,
    }),
  })
  const id = encodeURIComponent(draft.bugReportId)
  await Promise.all([
    putArtifact(config, id, 'capture', draft.captureUpload, pictures[0].png, 'image/png'),
    ...pictures.slice(1).map((shot, index) => putArtifact(config, id, `screenshot-${index}`, draft.additionalUploads?.[index], shot.png, 'image/png')),
    ...(events.length ? [putArtifact(
      config, id, 'debugger', draft.debuggerUpload,
      gzipSync(JSON.stringify({ events, durationMs: Math.round(durationMs) || undefined })), 'application/json',
    )] : []),
  ])
  const published = await call(config, `/api/v1/captures/${id}/finalize`, {
    method: 'POST', headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ debuggerContentEncoding: 'gzip' }),
  })
  const shareUrl = published.shareUrl
  const notesUrl = shareUrl.replace(/\/s\/([^/?#]+)$/, '/n/$1')
  try {
    await call(config, `/api/v1/reports/${id}/note`, {
      method: 'PUT', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ title, steps: noteSteps(shots) }),
    })
  } catch (error) {
    throw new Error(`The screenshots were saved as ${shareUrl}, but the notes could not be created: ${error.message}`)
  }
  return { url: shareUrl, notesUrl, steps: shots.length }
}
