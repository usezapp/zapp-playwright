import { spawn } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { rename, rm, stat } from 'node:fs/promises'
import { cleanText } from './clean.js'

const OVERLAY = readFileSync(new URL('./overlay.page.js', import.meta.url), 'utf8').trim()
const MOVE_MS = 500
const FOCUS_MS = 300
const LABEL_MS = 800
const RIPPLE_MS = 400
const TYPE_MS = 1500
const LETTER_MS = 45
const LETTERS = 80
const CARD_MS = 2000
const DRAW_TIMEOUT_MS = 1000
const HOLD = { action: 800, pass: 1200, fail: 1800 }

const LOADS = new Set(['Document', 'XHR', 'Fetch'])
const LOAD_MAX_MS = 10_000
const RENDER_MS = 300
const LEAD_MS = 300
const MIN_CUT_MS = 1000
const FPS = 25
const FFMPEG_TIMEOUT_MS = 120_000

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, Math.max(0, ms)))
const short = (text, max) => {
  const clean = cleanText(text, 1000)
  return clean.length > max ? `${clean.slice(0, max - 1)}…` : clean
}

export const readingMs = (text) => Math.min(2700, Math.max(700, text.length * 60 - 1300))

export function checkText({ target, visible, text, url }, pass) {
  if (url !== undefined) return `URL ${pass ? 'contains' : 'does not contain'} ${url}`
  if (visible === undefined) return `${pass ? 'Contains' : 'Does not contain'} "${text}"`
  const name = target.name ?? target.text ?? target.label ?? target.testId ?? target.selector ?? target.role
  return `"${name}" is ${visible === pass ? 'visible' : 'not visible'}`
}

export function createPace(page, rec, viewport) {
  const state = { x: Math.round(viewport.width / 2), y: Math.round(viewport.height / 2), caption: '' }
  const shown = []
  let holdUntil = 0
  let from = null

  const draw = async (command) => {
    let timer
    const late = new Promise((resolve) => { timer = setTimeout(resolve, DRAW_TIMEOUT_MS) })
    const expression = `(${OVERLAY})(${JSON.stringify({ ...command, state })})`
    const result = await Promise.race([page.evaluate(expression).catch(() => null), late])
    clearTimeout(timer)
    return result ?? {}
  }
  page.on('load', () => void draw({ kind: 'restore' }))

  return {
    shown,

    async begin() {
      await sleep(holdUntil - rec.offset())
      from = rec.offset()
    },

    end(hold = HOLD.action) {
      if (from === null) return
      holdUntil = rec.offset() + hold
      shown.push([from, holdUntil])
      from = null
    },

    async point(locator, timeout) {
      try {
        await locator.scrollIntoViewIfNeeded({ timeout })
        const box = await locator.boundingBox({ timeout: 1000 })
        if (!box) return null
        const before = { x: state.x, y: state.y }
        const inside = (value, size) => Math.min(size - 4, Math.max(4, value))
        state.x = inside(box.x + box.width / 2, viewport.width)
        state.y = inside(box.y + box.height / 2, viewport.height)
        const { typable } = await draw({ kind: 'move', from: before, box, delay: MOVE_MS })
        await sleep(MOVE_MS + FOCUS_MS)
        return { box, typable }
      } catch {
        return null
      }
    },

    async click() {
      await draw({ kind: 'click' })
      await sleep(RIPPLE_MS)
    },

    async type({ box, typable }, value) {
      if (!value) return
      const text = typable ? [...value].slice(0, LETTERS).join('') : '•'.repeat(8)
      const delay = Math.min(TYPE_MS, text.length * LETTER_MS)
      await draw({ kind: 'type', box, text, delay })
      await sleep(delay + 100)
    },

    async label(text, box) {
      await draw({ kind: 'label', text: short(text, 80), box })
      await sleep(LABEL_MS)
    },

    restore: () => draw({ kind: 'restore' }),

    async caption(text) {
      state.caption = short(text, 200)
      await draw({ kind: 'restore' })
      return readingMs(state.caption)
    },

    async check(pass, text, locator) {
      let box = null
      if (locator) {
        if (pass) await locator.scrollIntoViewIfNeeded({ timeout: 1000 }).catch(() => {})
        box = await locator.boundingBox({ timeout: 300 }).catch(() => null)
      }
      await draw({ kind: 'check', pass, text: short(text, 120), box })
      return pass ? HOLD.pass : HOLD.fail
    },

    async card({ verdict, title, summary, asserts }) {
      await draw({ kind: 'card', pass: verdict === 'pass', title: short(title, 120), text: short(summary, 280), counts: `${asserts.passed} passed · ${asserts.failed} failed` })
      await sleep(CARD_MS)
    },

    async bare(take) {
      await draw({ kind: 'hide' })
      try { return await take() } finally { await draw({ kind: 'show' }) }
    },
  }
}

export function idleCuts(shown, events) {
  const requests = events.filter((event) => event.kind === 'http.request' && LOADS.has(event.data.resourceType)).sort((a, b) => a.offsetMs - b.offsetMs)
  const pages = requests.filter((event) => event.data.resourceType === 'Document').map((event) => event.offsetMs)
  const abandoned = (start) => Math.min(pages.find((at) => at > start) ?? Infinity, start + LOAD_MAX_MS)
  const loads = requests.map(({ offsetMs, data }) => [offsetMs, data.durationMs === undefined ? abandoned(offsetMs) : offsetMs + data.durationMs])
  const cuts = []
  for (let index = 1; index < shown.length; index++) {
    const end = shown[index - 1][1]
    let keep = end
    for (const [start, done] of loads) {
      if (start <= keep && done > keep) keep = Math.min(done + RENDER_MS, end + LOAD_MAX_MS)
    }
    const until = shown[index][0] - LEAD_MS
    if (until - keep > MIN_CUT_MS) cuts.push([keep, until])
  }
  return cuts
}

export const shifted = (at, cuts) => cuts.reduce((left, [from, to]) => left - Math.min(Math.max(at - from, 0), to - from), at)

export function trimFilter(cuts) {
  const gone = cuts.map(([from, to]) => `gte(t,${(from / 1000).toFixed(3)})*lt(t,${(to / 1000).toFixed(3)})`).join('+')
  return `fps=${FPS},select='not(${gone})',setpts=N/(${FPS}*TB)`
}

function ffmpeg(args) {
  return new Promise((resolve, reject) => {
    const child = spawn('ffmpeg', args, { stdio: ['ignore', 'ignore', 'pipe'], timeout: FFMPEG_TIMEOUT_MS })
    let why = ''
    child.stderr.on('data', (chunk) => { why = (why + chunk).slice(-500) })
    child.on('error', (error) => reject(new Error(error.code === 'ENOENT' ? 'ffmpeg was not found' : error.message)))
    child.on('close', (code) => (code === 0 ? resolve() : reject(new Error(why.trim().split('\n').at(-1) || 'ffmpeg did not finish'))))
  })
}

export async function trimIdle(videoPath, shown, recording) {
  const cuts = idleCuts(shown, recording.events)
  if (!cuts.length) return recording
  const output = `${videoPath}.trimmed.webm`
  try {
    await ffmpeg(['-loglevel', 'error', '-y', '-i', videoPath, '-an', '-vf', trimFilter(cuts), '-c:v', 'libvpx', '-b:v', '2500k', '-qmin', '0', '-qmax', '50', '-crf', '8', '-deadline', 'realtime', '-cpu-used', '8', '-threads', '4', output])
    if (!(await stat(output)).size) throw new Error('ffmpeg wrote no video')
    await rename(output, videoPath)
  } catch (error) {
    await rm(output, { force: true })
    return { ...recording, warnings: [...recording.warnings, `Idle time was not cut from the video: ${cleanText(error.message, 200)}.`] }
  }
  const removed = cuts.reduce((sum, [from, to]) => sum + to - from, 0)
  return {
    ...recording,
    durationMs: shifted(recording.durationMs, cuts),
    events: recording.events.map((event) => ({ ...event, offsetMs: Math.round(shifted(event.offsetMs, cuts)) })),
    warnings: [...recording.warnings, `Idle time cut from the video: ${(removed / 1000).toFixed(1)} s.`],
  }
}
