// Uploads each recorded test to Zapp and prints one line per test, so an agent reads a verdict and a link
// instead of logs or page snapshots:
//   PASS  checkout › pays with a saved card  https://zapp.example/s/<id>
//   FAIL  checkout › shows the receipt  https://zapp.example/s/<id>
//         expect(locator).toBeVisible() failed ...
//
// Configuration comes from the environment (or reporter options of the same names in camelCase), which win; if
// they are not set, the sign-in stored by `zapp-playwright login` is used:
//   ZAPP_URL        the Zapp server, e.g. https://api.zapp.example
//   ZAPP_TOKEN      a personal access token with the `capture` scope
//   ZAPP_WORKSPACE  the workspace id the reports go to

import { readFile } from 'node:fs/promises'
import { gzipSync } from 'node:zlib'
import { randomUUID } from 'node:crypto'
import os from 'node:os'
import { basename } from 'node:path'
import { cleanText } from './clean.js'
import { resolveConfig } from './auth.js'

const STEP_KINDS = { 'test.step': 'action.step', 'pw:api': 'action.api', expect: 'action.expect' }

// The test's steps, Playwright calls and assertions as action events on the video's clock. The verdict of each
// assertion comes from the runner, not from whoever wrote the test.
export function actionEvents(steps, startedAt) {
  const events = []
  const walk = (list) => {
    for (const step of list) {
      const kind = STEP_KINDS[step.category]
      const at = step.startTime.getTime() - startedAt
      if (kind && at >= 0) {
        // Where in the spec, so a reviewer can match "Expect toHaveCount" to the line that asserted it.
        const where = step.location ? ` · ${basename(step.location.file)}:${step.location.line}` : ''
        events.push({
          category: 'action', kind, offsetMs: at,
          data: {
            type: step.category, targetLabel: cleanText(`${step.title}${where}`, 300), durationMs: step.duration,
            failed: Boolean(step.error),
            ...(step.error ? { message: firstLines(step.error.message, 3) } : {}),
          },
        })
      }
      walk(step.steps ?? [])
    }
  }
  walk(steps)
  return events
}

export function firstLines(text, count) {
  return cleanText(text, 4000).split('\n').map((line) => line.trim()).filter(Boolean).slice(0, count).join('\n')
}

const WRITES = new Set(['POST', 'PUT', 'PATCH', 'DELETE'])

// One line an agent can trust without opening the report: what the page wrote, and whether anything failed,
// even when every assertion passed.
export function networkSummary(events) {
  const network = events.filter((event) => event.category === 'network' && event.data?.method)
  const path = (url) => { try { return new URL(url).pathname } catch { return url } }
  const writes = network.filter((event) => WRITES.has(event.data.method))
    .map((event) => `${event.data.method} ${path(event.data.url)} ${event.data.failed ? 'failed' : event.data.status ?? '?'}`)
  const failed = network.filter((event) => event.data.failed || event.data.status >= 400).length
  const consoleErrors = events.filter((event) => event.category === 'console' && event.data?.level === 'error').length
  const shown = writes.length > 8 ? [...writes.slice(0, 8), `+${writes.length - 8} more`] : writes
  return `writes: ${shown.join(', ') || 'none'} · failed requests: ${failed} · console errors: ${consoleErrors}`
}

export function verdict(result) {
  return result.status === 'passed' ? 'PASS' : 'FAIL'
}

export function reportText(test, result, recording) {
  const name = test.titlePath().filter(Boolean).slice(1).join(' › ')
  const title = `${verdict(result)} · ${name}`.slice(0, 300)
  const lines = [
    `Playwright test ${result.status} in ${Math.round(result.duration)} ms (attempt ${result.retry + 1}).`,
    `Spec: ${test.location.file}:${test.location.line}`,
  ]
  const commit = process.env.GITHUB_SHA ?? process.env.ZAPP_COMMIT
  if (commit) lines.push(`Commit: ${commit}`)
  if (result.error) lines.push('', 'Error:', firstLines(result.error.message, 12))
  if (recording.warnings?.length) lines.push('', ...recording.warnings)
  return { title, description: lines.join('\n').slice(0, 11_000) }
}

export async function call(config, path, init) {
  const base = new URL(config.url)
  const endpoint = `${base.origin}${base.pathname.replace(/\/+$/, '')}/${path.replace(/^\/+/, '')}`
  const response = await fetch(endpoint, {
    ...init,
    headers: { Authorization: `Bearer ${config.token}`, 'X-Zapp-Workspace': config.workspace, ...init.headers },
  })
  if (!response.ok) {
    let message = `HTTP ${response.status}`
    try { message = (await response.json()).message ?? message } catch { /* keep the status */ }
    throw new Error(`${path}: ${message}`)
  }
  return response.status === 204 ? null : response.json()
}

// Straight to the bucket with the presigned URL the server issued, so nothing large passes through the server. If the
// bucket cannot be reached or refuses (an expired URL), it goes through the server instead.
export async function putArtifact(config, id, kind, target, body, contentType) {
  if (target?.method === 'PUT' && /^https:\/\//.test(target.url ?? '')) {
    try {
      const response = await fetch(target.url, { method: 'PUT', headers: target.headers ?? { 'Content-Type': contentType }, body })
      if (response.ok) return
    } catch {
    }
  }
  await call(config, `/api/v1/captures/${id}/upload/${kind}`, { method: 'PUT', headers: { 'Content-Type': contentType }, body })
}

// The capture flow the extension uses: draft, upload the video and the debugger events, then publish.
export async function upload(config, { title, description, environment, video, events, durationMs }) {
  const draft = await call(config, '/api/v1/captures/upload-sessions', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'Idempotency-Key': randomUUID() },
    body: JSON.stringify({
      attachmentType: 'video', captureContentType: 'video/webm', hasDebuggerPayload: true,
      title, description, environment,
    }),
  })
  const id = encodeURIComponent(draft.bugReportId)
  await putArtifact(config, id, 'capture', draft.captureUpload, video, 'video/webm')
  await putArtifact(
    config, id, 'debugger', draft.debuggerUpload,
    gzipSync(JSON.stringify({ events, durationMs: Math.round(durationMs) || undefined })), 'application/json',
  )
  const published = await call(config, `/api/v1/captures/${id}/finalize`, {
    method: 'POST', headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ debuggerContentEncoding: 'gzip' }),
  })
  return published.shareUrl
}

export default class ZappReporter {
  constructor(options = {}) {
    this.options = options
    this.pending = []
  }

  printsToStdio() {
    return true
  }

  onBegin() {
    this.ready = this.setup()
  }

  // The upload config, or undefined (after saying why) when there is nothing to upload to.
  async setup() {
    try {
      const config = await resolveConfig(this.options)
      const missing = Object.entries({ ZAPP_URL: 'url', ZAPP_TOKEN: 'token', ZAPP_WORKSPACE: 'workspace' })
        .filter(([, key]) => !config[key]).map(([name]) => name)
      if (!missing.length) return config
      console.log(`zapp: not uploading, run \`bunx @usezapp/playwright login\` or set ${missing.join(', ')}`)
    } catch (error) {
      console.log(`zapp: not uploading, ${error.message}`)
    }
  }

  onTestEnd(test, result) {
    this.pending.push(this.report(test, result).then((line) => console.log(line)))
  }

  async report(test, result) {
    const name = test.titlePath().filter(Boolean).slice(1).join(' › ')
    const head = `${verdict(result)}  ${name}`
    const error = result.error ? `\n      ${firstLines(result.error.message, 2).replace(/\n/g, '\n      ')}` : ''
    const video = result.attachments.find((item) => item.name === 'zapp-video')
    const eventsFile = result.attachments.find((item) => item.name === 'zapp-events')
    if (!video?.path || !eventsFile?.body) return `${head}  (no recording: use test from @usezapp/playwright)${error}`
    const recording = JSON.parse(eventsFile.body.toString())
    const summary = `\n      ${networkSummary(recording.events)}`
    const config = await (this.ready ??= this.setup())
    if (!config) return `${head}${summary}${error}`
    try {
      const events = [...recording.events, ...actionEvents(result.steps, recording.startedAt)]
        .sort((a, b) => a.offsetMs - b.offsetMs)
      const project = test.parent.project()?.use ?? {}
      const environment = {
        capturedAt: new Date(recording.startedAt).toISOString(), url: recording.url, os: os.platform(),
        osVersion: os.release(), browser: project.browserName ?? project.defaultBrowserType,
        windowWidth: recording.viewport?.width, windowHeight: recording.viewport?.height,
        timezone: Intl.DateTimeFormat().resolvedOptions().timeZone,
      }
      const link = await upload(config, {
        ...reportText(test, result, recording), environment, events,
        video: await readFile(video.path), durationMs: recording.durationMs,
      })
      return `${head}  ${link}${summary}${error}`
    } catch (failure) {
      return `${head}  (upload failed: ${failure.message})${summary}${error}`
    }
  }

  async onEnd() {
    await Promise.all(this.pending)
  }
}
