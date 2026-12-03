// The test fixture. It records the page as a video and collects console and network events while the test
// runs, then attaches both to the test result. The reporter (./reporter.js) adds the test's steps and
// assertions and uploads everything to Zapp. Nothing here reads the DOM for the test author or the agent.

import { test as base, expect } from '@playwright/test'
import { body, cleanHeaders, cleanText, cleanUrl } from './clean.js'

const MAX_EVENTS = 6000
const MAX_BODY_READS = 50

async function record(page, browserName, testInfo) {
  const videoPath = testInfo.outputPath('zapp.webm')
  await page.screencast.start({ path: videoPath, size: page.viewportSize() ?? undefined })
  const startedAt = Date.now()
  await page.screencast.showActions().catch(() => {}) // marks each click and fill in the video
  const events = []
  const warnings = []
  const offset = () => Date.now() - startedAt
  const add = (category, kind, data, details, at = offset()) => {
    if (events.length < MAX_EVENTS) events.push({ category, kind, offsetMs: Math.max(0, at), data, details })
    else if (!warnings.length) warnings.push('Diagnostic data reached the capture limit.')
  }

  page.on('console', (message) => add('console', 'console.log', { level: message.type(), message: cleanText(message.text()) }))
  page.on('pageerror', (error) => add('console', 'console.log', { level: 'error', message: cleanText(error.stack ?? error.message) }))

  // Network detail (headers, bodies, timing) comes from the Chrome DevTools Protocol, so only Chromium has it.
  let cdp
  const requests = new Map()
  let bodyReads = 0
  if (browserName === 'chromium') {
    cdp = await page.context().newCDPSession(page)
    await cdp.send('Network.enable', { maxTotalBufferSize: 4 * 1024 * 1024, maxResourceBufferSize: 65_536, maxPostDataSize: 32_768 })
    cdp.on('Network.requestWillBeSent', (params) => {
      const url = cleanUrl(params.request.url)
      if (!url) return
      requests.set(params.requestId, {
        at: offset(), timestamp: params.timestamp,
        data: { method: params.request.method, url, transport: 'http', resourceType: params.type },
        details: { request: { method: params.request.method, url, headers: cleanHeaders(params.request.headers), body: body(params.request.postData) } },
      })
    })
    cdp.on('Network.responseReceived', (params) => {
      const request = requests.get(params.requestId)
      if (!request) return
      request.data.status = params.response.status
      request.details.response = {
        status: params.response.status, statusText: cleanText(params.response.statusText),
        headers: cleanHeaders(params.response.headers), contentType: cleanText(params.response.mimeType),
        body: { state: 'unavailable' },
      }
    })
    const done = async (params, failed) => {
      const request = requests.get(params.requestId)
      if (!request) return
      requests.delete(params.requestId)
      request.data.durationMs = Math.max(0, Math.round((params.timestamp - request.timestamp) * 1000))
      request.details.timing = { durationMs: request.data.durationMs }
      if (failed) {
        request.data.failed = true
        request.details.failure = cleanText(params.errorText)
      } else if (request.details.response && ['XHR', 'Fetch', 'Document'].includes(request.data.resourceType)) {
        if (params.encodedDataLength > 65_536) request.details.response.body = { state: 'truncated' }
        else if (bodyReads++ < MAX_BODY_READS) {
          const response = await cdp.send('Network.getResponseBody', { requestId: params.requestId }).catch(() => null)
          if (response) request.details.response.body = body(response.body, response.base64Encoded)
        }
      }
      add('network', 'http.request', request.data, request.details, request.at)
    }
    cdp.on('Network.loadingFinished', (params) => void done(params, false))
    cdp.on('Network.loadingFailed', (params) => void done(params, true))
  }

  return async function stop() {
    // Screencast frames arrive after the page paints, so stopping right after the last assertion drops the final
    // state from the video. Hold it on screen briefly so the reviewer sees the result the test checked.
    // ponytail: fixed hold, wait for the next frame via screencast onFrame if 1s proves too short or too long.
    await page.waitForTimeout(1000).catch(() => {})
    const url = cleanUrl(page.url())
    for (const request of requests.values()) {
      add('network', 'http.request', request.data, { ...request.details, state: 'incomplete' }, request.at)
    }
    const durationMs = offset()
    await cdp?.detach().catch(() => {})
    await page.screencast.stop()
    await testInfo.attach('zapp-video', { path: videoPath, contentType: 'video/webm' })
    await testInfo.attach('zapp-events', {
      contentType: 'application/json',
      body: JSON.stringify({ startedAt, durationMs, url, viewport: page.viewportSize(), events, warnings }),
    })
  }
}

export const test = base.extend({
  page: async ({ page, browserName }, use, testInfo) => {
    const stop = await record(page, browserName, testInfo)
    await use(page)
    await stop()
  },
})

// Asserts that `locator` shows `text`, then drags the mouse across that text so the video points at exactly what
// was checked. The assertion is the proof; the drag only guides the reviewer's eye.
export async function showText(page, locator, text) {
  await expect(locator).toContainText(text)
  const target = locator.getByText(text, { exact: false }).first()
  const box = await target.boundingBox()
  if (!box) return
  const y = box.y + box.height / 2
  await page.mouse.move(box.x + 1, y)
  await page.mouse.down()
  await page.mouse.move(box.x + box.width - 1, y, { steps: 15 })
  await page.mouse.up()
  await page.waitForTimeout(600) // long enough to see the selection in the video
}

export { expect }
