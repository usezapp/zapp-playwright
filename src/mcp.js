// MCP server (JSON-RPC over stdio, one message per line) that lets a coding agent drive a local Chromium and leave
// a Zapp report as proof. One session at a time. Written by hand: the protocol part is small, and it keeps the
// package free of runtime dependencies.

import { spawn } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { platform, release, tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { createInterface } from 'node:readline'
import { login, requireConfig, resolveConfig } from './auth.js'
import { cleanText, cleanUrl } from './clean.js'
import { MAX_STEPS, markFrom, pageTitle, stepTitle, uploadGuide } from './guide.js'
import { checkTarget, describeTarget, locatorFor } from './locator.js'
import { checkText, createPace, trimIdle } from './pace.js'
import { openReport } from './report-read.js'
import { upload as uploadReport, firstLines, networkSummary } from './reporter.js'

const { version } = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'))
const PROTOCOL_VERSION = '2025-03-26'
const ACTION_TIMEOUT_MS = 10_000
const EXPECT_TIMEOUT_MS = 5000
const SNAPSHOT_LINES = 250
const SNAPSHOT_CHARS = 12_000

const string = { type: 'string' }
const target = {
  type: 'object',
  description: 'The element: exactly one of role (with optional name), testId, label, text or selector.',
  properties: { role: string, name: string, testId: string, label: string, text: string, selector: string },
}

// name -> { description, schema, run(args, ctx) }. A schema is a small JSON Schema subset, checked by `validate`.
const TOOLS = {
  login: {
    description: 'Sign in to Zapp from here: opens the browser on the Zapp sign-in page and stores the sign-in. Call it when another tool says you are not signed in, then tell the user to finish signing in in the browser.',
    schema: { type: 'object', properties: { workspace: { ...string, description: 'Workspace id; default the one the account opens in.' } } },
    run: (args, ctx) => ctx.login(args),
  },
  start_session: {
    description: 'Start a browser and recording, and open url. Call first; one session at a time.',
    schema: {
      type: 'object', required: ['url', 'title'],
      properties: {
        url: { ...string, description: 'The page to open.' }, title: { ...string, description: 'What is being proven; becomes the report title.' },
        viewport: { type: 'object', properties: { width: { type: 'number' }, height: { type: 'number' } }, description: 'Default 1280x720.' },
        downloadChromium: { type: 'boolean', description: 'Only after the user agreed: download Chromium once when no Chrome, Chromium or Edge is installed.' },
        cdpEndpoint: { ...string, description: 'Use a browser that is already running with remote debugging (for example Moli at http://127.0.0.1:9333) instead of launching one.' },
        mode: { ...string, enum: ['video', 'guide'], description: 'video (default): a recording with a verdict, to prove a change. guide: a step-by-step guide like Tango: every navigate, click, fill, press and select becomes a step with a screenshot, and finish returns the notes link. A guide needs no ffmpeg.' },
      },
    },
    run: (args, ctx) => ctx.start(args),
  },
  navigate: {
    description: 'Go to a URL.', schema: { type: 'object', required: ['url'], properties: { url: string } },
    run: ({ url }, ctx) => {
      checkUrl(url)
      return ctx.act({ title: () => pageTitle(url), when: 'after', label: `goto ${url}` }, async (page) => { await page.goto(url); return { url: cleanUrl(page.url()) } })
    },
  },
  click: {
    description: 'Click an element.', schema: { type: 'object', required: ['target'], properties: { target } },
    run: ({ target: where }, ctx) => ctx.act({ title: () => stepTitle('Click', where), where, label: `click ${describeTarget(where)}`, show: (pace, hit) => hit && pace.click() }, async (page, options) => { await locatorFor(page, where).click(options); return { clicked: true } }),
  },
  fill: {
    description: 'Type into an input. The value is not recorded as an event, but it can show in the video (except in password fields) and in request bodies the page sends; request-body fields exactly equal to it are redacted before upload. In a guide the step screenshot is taken before the text is typed, but later screenshots can show the field filled. Do not type real secrets.',
    schema: { type: 'object', required: ['target', 'value'], properties: { target, value: string } },
    // The label has no value on purpose. Password inputs show dots in the video; other fields show the text.
    run: ({ target: where, value }, ctx) => ctx.act({ title: () => stepTitle('Type in', where), where, label: `fill ${describeTarget(where)} (value not recorded)`, show: (pace, hit) => hit && pace.type(hit, value) }, async (page, options) => {
      await locatorFor(page, where).fill(value, options)
      if (value) ctx.session().filled.add(value)
      return { filled: true }
    }),
  },
  press: {
    description: 'Press a key, e.g. Enter or Control+A.', schema: { type: 'object', required: ['key'], properties: { key: string } },
    run: ({ key }, ctx) => ctx.act({ title: () => `Press ${key}`, when: 'after', label: `press ${key}`, show: (pace) => pace.label(key) }, async (page) => { await page.keyboard.press(key); return { pressed: key } }),
  },
  select: {
    description: 'Choose an option (by value or label) in a select.',
    schema: { type: 'object', required: ['target', 'value'], properties: { target, value: string } },
    run: ({ target: where, value }, ctx) => ctx.act({ title: () => stepTitle('Select', where, value), where, label: `select ${JSON.stringify(value)} in ${describeTarget(where)}`, show: (pace, hit) => hit && pace.label(value, hit.box) }, async (page, options) => { await locatorFor(page, where).selectOption(value, options); return { selected: value } }),
  },
  snapshot: {
    description: 'A compact accessibility tree of the page plus its data-testid elements, to pick targets with. Not recorded.',
    schema: { type: 'object', properties: {} },
    run: async (_args, ctx) => {
      const { page } = ctx.session()
      // The tree shows what is typed into fields: passwords are taken out of it before it is cut to size.
      const passwords = await page.locator('input[type=password]').evaluateAll((inputs) => inputs.map((input) => input.value))
      let aria = await page.locator('body').ariaSnapshot()
      for (const value of passwords.flatMap((text) => [text, text.replace(/\s+/g, ' ').trim()])) {
        if (value) aria = aria.replaceAll(JSON.stringify(value).slice(1, -1), '[REDACTED]').replaceAll(value, '[REDACTED]')
      }
      const lines = aria.split('\n')
      let tree = lines.slice(0, SNAPSHOT_LINES).join('\n')
      const cut = lines.length > SNAPSHOT_LINES || tree.length > SNAPSHOT_CHARS
      tree = tree.slice(0, SNAPSHOT_CHARS) + (cut ? '\n… (trimmed)' : '')
      const testIds = await page.evaluate(() => [...document.querySelectorAll('[data-testid]')].slice(0, 60).map((element) => ({
        testId: element.getAttribute('data-testid'), tag: element.tagName.toLowerCase(), text: (element.innerText || (element.type === 'password' ? '' : element.value) || '').trim().slice(0, 60),
      })))
      return { url: cleanUrl(page.url()), title: await page.title(), tree, testIds }
    },
  },
  screenshot: {
    description: 'A PNG screenshot of the page, for when the tree is not enough. Not recorded.', schema: { type: 'object', properties: {} },
    run: async (_args, ctx) => {
      const { page, pace } = ctx.session()
      const png = await (pace ? pace.bare(() => page.screenshot()) : page.screenshot())
      return { image: png.toString('base64') }
    },
  },
  expect: {
    description: 'Check something and record it as a pass or fail assertion: target visible (true or false), target contains text, or the page url contains a string. Give one of visible, text, url.',
    schema: { type: 'object', properties: { target, visible: { type: 'boolean' }, text: string, url: string } },
    run: (args, ctx) => ctx.expect(args),
  },
  note: {
    description: 'Say why you are doing the next step. Recorded as a step on the timeline. In a guide session it is the description of the next step (title overrides the automatic one, like Click "Save"); a note that no action follows becomes a text-only step.',
    schema: { type: 'object', required: ['text'], properties: { text: string, title: { ...string, description: 'Guide sessions only: the title of the next step.' } } },
    run: ({ text, title }, ctx) => ctx.note({ text, title }),
  },
  finish: {
    description: 'Stop recording, upload to Zapp and return the report link. A proof session needs the verdict and a short summary. A guide session needs only the summary and returns url (the report) and notesUrl (the step-by-step notes).',
    schema: {
      type: 'object', required: ['summary'],
      properties: { verdict: { type: 'string', enum: ['pass', 'fail'] }, summary: string, saveTest: { type: 'boolean', description: 'Save the session as a test case for Repeat test in Zapp Desktop.' } },
    },
    run: (args, ctx) => ctx.finish(args),
  },
  cancel: {
    description: 'Throw the session away without uploading.', schema: { type: 'object', properties: {} },
    run: (_args, ctx) => ctx.cancel(),
  },
  get_report: {
    description: 'Read a Zapp report from its share link, without opening a browser: title, description, environment and what went wrong (console errors, failed requests, failed step, last action); signed in, also its comments and linked resources. Start here, then use get_console_logs, get_network_requests, get_network_request, get_actions, get_user_steps, get_report_chapters, list_screens and get_screen_at. Public and link-shared reports work without a sign-in (a link with #share=<token> too); a private report needs the login tool first.',
    schema: { type: 'object', required: ['url'], properties: { url: { ...string, description: 'The report link, e.g. https://zapp.example/app/s/<id>.' } } },
    run: async ({ url }, ctx) => (await ctx.reader(url)).report(),
  },
  get_actions: {
    description: 'The steps and user actions of a report, in order, with the time on the recording and which failed.',
    schema: { type: 'object', required: ['url'], properties: { url: string, limit: { type: 'number', description: 'Default 100.' } } },
    run: async ({ url, ...options }, ctx) => (await ctx.reader(url)).actions(options),
  },
  get_console_logs: {
    description: 'The console messages of a report with their level and time on the recording.',
    schema: {
      type: 'object', required: ['url'],
      properties: { url: string, level: { type: 'string', description: 'Only this level, e.g. error or warn.' }, search: { ...string, description: 'At least 2 characters.' }, limit: { type: 'number', description: 'Default 100.' } },
    },
    run: async ({ url, ...options }, ctx) => (await ctx.reader(url)).consoleLogs(options),
  },
  get_network_requests: {
    description: 'The network requests of a report: id, time, method, status, url. failedOnly keeps the ones that failed or answered 4xx or 5xx. search looks inside urls and in recorded request and response bodies. Use an id with get_network_request for headers and bodies.',
    schema: {
      type: 'object', required: ['url'],
      properties: { url: string, failedOnly: { type: 'boolean' }, search: { ...string, description: 'At least 2 characters.' }, limit: { type: 'number', description: 'Default 100.' } },
    },
    run: async ({ url, ...options }, ctx) => (await ctx.reader(url)).network(options),
  },
  get_network_request: {
    description: 'One network request of a report with its request and response headers and bodies (bodies are trimmed to 4000 characters).',
    schema: { type: 'object', required: ['url', 'requestId'], properties: { url: string, requestId: { ...string, description: 'The id from get_network_requests.' } } },
    run: async ({ url, requestId }, ctx) => (await ctx.reader(url)).request({ requestId }),
  },
  get_user_steps: {
    description: 'What the user did in a report as readable steps with times, for example Clicked "Pay now" button, Went to /checkout. Typed values are never recorded. Needs a sign-in.',
    schema: { type: 'object', required: ['url'], properties: { url: string } },
    run: async ({ url }, ctx) => (await ctx.reader(url)).steps(),
  },
  get_report_chapters: {
    description: 'A report split into chapters at each navigation and each error, with start and end times in milliseconds. Needs a sign-in.',
    schema: { type: 'object', required: ['url'], properties: { url: string } },
    run: async ({ url }, ctx) => (await ctx.reader(url)).chapters(),
  },
  list_screens: {
    description: 'The screen snapshots taken while a report was recorded (what was on screen, as text): time, why it was taken, page url and title. Read one with get_screen_at. Needs a sign-in.',
    schema: { type: 'object', required: ['url'], properties: { url: string } },
    run: async ({ url }, ctx) => (await ctx.reader(url)).screens(),
  },
  get_screen_at: {
    description: 'What was on screen at a time of a report (atMs, milliseconds on its timeline): the latest snapshot at or before it, with the page url, viewport, scroll position and a text outline of the page. Needs a sign-in.',
    schema: { type: 'object', required: ['url', 'atMs'], properties: { url: string, atMs: { type: 'number' } } },
    run: async ({ url, atMs }, ctx) => (await ctx.reader(url)).screenAt({ atMs }),
  },
  get_frame: {
    description: 'A picture of the recording of a report at a time (atMs, milliseconds on its timeline, as in the other tools): the video frame, or the screenshot for a screenshot report. Needs ffmpeg on this machine for videos. Private reports need a sign-in.',
    schema: { type: 'object', required: ['url', 'atMs'], properties: { url: string, atMs: { type: 'number' } } },
    run: async ({ url, atMs }, ctx) => (await ctx.reader(url)).frame({ atMs }),
  },
  add_comment: {
    description: 'Comment on a report, optionally pinned to a time (offsetMs, milliseconds on its timeline). Workspace members only, and the sign-in must allow writing; with a read-only sign-in Zapp answers that a token with write access is needed.',
    schema: { type: 'object', required: ['url', 'body'], properties: { url: string, body: string, offsetMs: { type: 'number' } } },
    run: async ({ url, ...input }, ctx) => (await ctx.reader(url)).comment(input),
  },
}

// Argument validation. Returns an error message, or null.
export function validate(schema, value, path = '') {
  const name = path || 'arguments'
  if (schema.type === 'object') {
    if (!value || typeof value !== 'object' || Array.isArray(value)) return `${name} must be an object`
    for (const key of schema.required ?? []) if (value[key] === undefined) return `${path ? `${path}.` : ''}${key} is required`
    for (const [key, child] of Object.entries(value)) {
      const childSchema = schema.properties?.[key]
      if (!childSchema) return `${path ? `${path}.` : ''}${key} is not a known argument`
      const problem = validate(childSchema, child, path ? `${path}.${key}` : key)
      if (problem) return problem
    }
    return null
  }
  if (typeof value !== schema.type || (schema.type === 'number' && !Number.isFinite(value))) return `${name} must be a ${schema.type}`
  if (schema.enum && !schema.enum.includes(value)) return `${name} must be one of ${schema.enum.join(', ')}`
  return null
}

// Only web pages: no file:, chrome:, data:, javascript: or about: (except about:blank).
export function checkUrl(value) {
  let url
  try { url = new URL(value) } catch { throw new Error(`${value} is not a valid absolute URL`) }
  if (!['http:', 'https:'].includes(url.protocol) && value !== 'about:blank') throw new Error(`Only http(s) URLs (or about:blank) are allowed, not ${url.protocol}`)
}

// Request-body fields that exactly equal a value typed with `fill` are replaced before the report leaves the machine.
export function redactFilled(events, values) {
  if (!values.size) return events
  const scrub = (value) => typeof value === 'string' ? (values.has(value) ? '[REDACTED]' : value)
    : Array.isArray(value) ? value.map(scrub)
      : value && typeof value === 'object' ? Object.fromEntries(Object.entries(value).map(([key, child]) => [key, scrub(child)])) : value
  return events.map((event) => {
    const body = event.details?.request?.body
    if (body?.state !== 'captured') return event
    return { ...event, details: { ...event.details, request: { ...event.details.request, body: { ...body, value: scrub(body.value) } } } }
  })
}

export function checkCdpEndpoint(value) {
  let url
  try { url = new URL(value) } catch { throw new Error(`${value} is not a valid URL`) }
  if (!['http:', 'https:', 'ws:', 'wss:'].includes(url.protocol) || !['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname)) {
    throw new Error('cdpEndpoint must be an http or ws URL on this machine (127.0.0.1 or localhost).')
  }
}

const rpcError =(code, message) => Object.assign(new Error(message), { code })
const text = (value) => ({ content: [{ type: 'text', text: typeof value === 'string' ? value : JSON.stringify(value) }] })

const NO_BROWSER = 'No Chrome, Chromium or Edge was found. Ask the user which of these to do, and do not choose for them: (1) download Chromium once with Playwright (about 150 MB): call start_session again with downloadChromium true; (2) use a browser that is already running with remote debugging, for example Moli at http://127.0.0.1:9333: call start_session again with cdpEndpoint set to its address.'

function installBrowser(name) {
  const cli = join(dirname(createRequire(import.meta.url).resolve('playwright-core/package.json')), 'cli.js')
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [cli, 'install', name], { stdio: ['ignore', 'ignore', 'inherit'] })
    child.on('error', reject)
    child.on('exit', (code) => (code === 0 ? resolve() : reject(new Error(`playwright-core install ${name} exited with ${code}`))))
  })
}

async function launch({ viewport, downloadChromium, cdpEndpoint }) {
  const { chromium } = await import('playwright-core')
  if (cdpEndpoint) {
    const browser = await chromium.connectOverCDP(cdpEndpoint)
    const page = await (browser.contexts()[0] ?? await browser.newContext()).newPage()
    await page.setViewportSize(viewport)
    return { browser, page, attached: true }
  }
  const attempt = (channel) => chromium.launch({ channel, headless: !process.env.ZAPP_HEADED })
  let browser = await attempt('chrome').catch(() => attempt('msedge')).catch(() => attempt(undefined)).catch(() => null)
  if (!browser) {
    if (!downloadChromium) throw new Error(NO_BROWSER)
    await installBrowser('chromium')
    browser = await attempt(undefined)
  }
  const page = await (await browser.newContext({ viewport })).newPage()
  return { browser, page }
}

async function closeBrowser({ browser, page, attached }) {
  if (attached) await page.close().catch(() => {})
  await browser.close().catch(() => {})
}

// `deps` lets tests replace the sign-in, the upload and the browser.
export function createMcp({ getConfig = resolveConfig, upload = uploadReport, publishGuide = uploadGuide, launchBrowser = launch, signIn = login } = {}) {
  let current = null // the one session
  let signing = null

  const ctx = {
    async login({ workspace }) {
      const stored = await getConfig().then(requireConfig).catch(() => null)
      if (stored) return { signedIn: true, workspace: stored.workspace }
      if (!signing) {
        let announce
        const opened = new Promise((resolve) => (announce = resolve))
        const done = signIn({ workspace, choose: async (items) => items[0], log: (line) => announce({ url: line.match(/https?:\/\/\S+/)?.[0] }) })
          .then((credentials) => console.error(`zapp-playwright: signed in, workspace ${credentials.workspace.name}`), (error) => {
            console.error(`zapp-playwright: sign-in failed: ${error.message}`)
            announce({ error })
          })
          .finally(() => { signing = null })
        signing = { opened, done }
      }
      const { url, error } = await Promise.race([signing.opened, signing.done.then(() => ({}))])
      if (error) throw error
      return { waitingForSignIn: true, url, message: 'The browser opened on the Zapp sign-in page. Tell the user to sign in there; once it says signed in, continue. If it did not open, give the user the url.' }
    },

    async reader(url) {
      return openReport(url, await getConfig().catch(() => null))
    },

    session() {
      if (!current) throw new Error('No session. Call start_session first.')
      if (current.stopped) throw new Error('The session is stopped, only finish (to retry the upload) or cancel work.')
      return current
    },

    async start({ url, title, viewport = { width: 1280, height: 720 }, downloadChromium, cdpEndpoint, mode = 'video' }) {
      if (current) throw new Error('A session is already running. Call finish or cancel first.')
      checkUrl(url)
      if (cdpEndpoint) checkCdpEndpoint(cdpEndpoint)
      requireConfig(await getConfig()) // fail before opening a browser
      const dir = await mkdtemp(join(tmpdir(), 'zapp-session-'))
      const guide = mode === 'guide'
      let launched
      try {
        launched = await launchBrowser({ viewport, downloadChromium, cdpEndpoint })
        launched.page.setDefaultTimeout(ACTION_TIMEOUT_MS)
        const { recordPage } = await import('./record.js')
        const videoFile = guide ? null : join(dir, 'zapp.webm')
        const rec = await recordPage(launched.page, 'chromium', videoFile, { marks: false }).catch(async (error) => {
          if (guide || !/ffmpeg/i.test(error.message)) throw error
          await launched.page.screencast.stop().catch(() => {})
          await installBrowser('ffmpeg')
          return recordPage(launched.page, 'chromium', videoFile, { marks: false })
        })
        current = {
          ...launched, rec, dir, title, videoPath: videoFile, viewport, asserts: { passed: 0, failed: 0 }, filled: new Set(),
          guide, shots: [], pending: null, pace: guide ? null : createPace(launched.page, rec, viewport),
        }
      } catch (error) {
        if (launched) await closeBrowser(launched)
        await rm(dir, { recursive: true, force: true })
        throw error
      }
      return ctx.act({ title: () => pageTitle(url), when: 'after', label: `goto ${url}` }, async (page) => { await page.goto(url); return { started: true, url: cleanUrl(page.url()) } })
    },

    async act({ title, where, when = 'before', label, show }, fn) {
      const session = ctx.session()
      if (!session.guide) return ctx.paced({ where, show, label }, fn)
      if (session.shots.length >= MAX_STEPS) throw new Error(`A guide holds at most ${MAX_STEPS} steps. Call finish.`)
      const before = when === 'before' ? await ctx.capture(where).catch(() => null) : null
      const result = await ctx.step('action.api', label, fn)
      const shot = before ?? await ctx.capture(undefined)
      ctx.addShot({ ...shot, title: title() })
      return { ...result, step: session.shots.length }
    },

    async paced({ where, show, label }, fn) {
      const { page, pace } = ctx.session()
      await pace.begin()
      try {
        const started = Date.now()
        const hit = where ? await pace.point(locatorFor(page, where), ACTION_TIMEOUT_MS) : null
        const timeout = hit ? ACTION_TIMEOUT_MS : Math.max(1000, ACTION_TIMEOUT_MS - (Date.now() - started))
        await show?.(pace, hit)
        return await ctx.step('action.api', label, (current) => fn(current, { timeout }))
      } finally {
        await pace.restore()
        pace.end()
      }
    },

    async capture(where) {
      const { page } = ctx.session()
      let mark
      if (where) {
        const locator = locatorFor(page, where)
        await locator.scrollIntoViewIfNeeded()
        const box = await locator.boundingBox()
        const view = page.viewportSize() ?? await page.evaluate(() => ({ width: innerWidth, height: innerHeight }))
        mark = markFrom(box, view)
      }
      return { png: await page.screenshot(), mark }
    },

    addShot(shot) {
      const session = ctx.session()
      const pending = session.pending
      session.pending = null
      session.shots.push({ ...shot, title: pending?.title ?? shot.title, text: pending?.text ?? '' })
    },

    flushNote() {
      const session = ctx.session()
      if (!session.pending) return
      session.shots.push({ png: null, title: session.pending.title, text: session.pending.text })
      session.pending = null
    },

    // Runs `fn(page)` and puts it on the timeline as an action, with the failure if it throws.
    async step(kind, label, fn, type = 'pw:api') {
      const session = ctx.session()
      const at = session.rec.offset()
      const started = Date.now()
      const data = { type, targetLabel: cleanText(label, 300) }
      try {
        const result = await fn(session.page)
        session.rec.add('action', kind, { ...data, durationMs: Date.now() - started, failed: false }, undefined, at)
        return result
      } catch (error) {
        const message = firstLines(error.message, 3)
        session.rec.add('action', kind, { ...data, durationMs: Date.now() - started, failed: true, message }, undefined, at)
        throw new Error(message)
      }
    },

    mark(label, failed = false) {
      ctx.session().rec.add('action', 'action.step', { type: 'test.step', targetLabel: cleanText(label, 300), failed })
      return { noted: true }
    },

    async note({ text, title }) {
      const session = ctx.session()
      if (session.guide) {
        if (!text.trim()) throw new Error('A note needs some text.')
        ctx.flushNote()
        session.pending = { text, title }
      }
      if (!session.pace) return ctx.mark(`Note: ${text}`)
      await session.pace.begin()
      const noted = ctx.mark(`Note: ${text}`)
      session.pace.end(await session.pace.caption(text))
      return noted
    },

    async expect({ target: where, visible, text: wanted, url }) {
      const session = ctx.session()
      const given = [visible, wanted, url].filter((value) => value !== undefined).length
      if (given !== 1) throw new Error('expect needs exactly one of visible, text, url')
      if (url === undefined) {
        if (!where) throw new Error('expect with visible or text needs a target')
        checkTarget(where)
      } else if (where) throw new Error('expect with url takes no target')
      const label = url !== undefined ? `expect url contains ${JSON.stringify(url)}`
        : visible !== undefined ? `expect ${describeTarget(where)} ${visible ? 'visible' : 'hidden'}` : `expect ${describeTarget(where)} contains ${JSON.stringify(wanted)}`
      await session.pace?.begin()
      const at = session.rec.offset()
      const started = Date.now()
      const options = { timeout: EXPECT_TIMEOUT_MS }
      let message
      try {
        if (url !== undefined) await session.page.waitForURL((current) => current.href.includes(url), options)
        else if (visible !== undefined) await locatorFor(session.page, where).waitFor({ state: visible ? 'visible' : 'hidden', ...options })
        else await locatorFor(session.page, where).filter({ hasText: new RegExp(wanted.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')) }).waitFor({ state: 'attached', ...options })
      } catch (error) {
        message = firstLines(error.message, 3)
      }
      session.asserts[message ? 'failed' : 'passed']++
      session.rec.add('action', 'action.expect', {
        type: 'expect', targetLabel: cleanText(label, 300), durationMs: Date.now() - started, failed: Boolean(message), ...(message ? { message } : {}),
      }, undefined, at)
      if (session.pace) {
        const shown = checkText({ target: where, visible, text: wanted, url }, !message)
        session.pace.end(await session.pace.check(!message, shown, where && locatorFor(session.page, where)))
      }
      return message ? { pass: false, message } : { pass: true }
    },

    async finish({ verdict, summary, saveTest }) {
      const session = current
      if (!session) throw new Error('No session. Call start_session first.')
      if (!session.guide && !verdict) throw new Error('verdict is required (pass or fail) to finish a proof session.')
      const config = requireConfig(await getConfig())
      if (!session.stopped) {
        if (session.guide) ctx.flushNote()
        else {
          await session.pace.begin()
          ctx.mark(`Verdict ${verdict.toUpperCase()}: ${summary}`, verdict === 'fail')
          await session.pace.card({ verdict, title: session.title, summary, asserts: session.asserts })
          session.pace.end(0)
        }
        session.recording = await session.rec.stop()
        await closeBrowser(session)
        session.stopped = true
        if (session.pace) session.recording = await trimIdle(session.videoPath, session.pace.shown, session.recording)
      }
      const { recording } = session
      const events = redactFilled([...recording.events], session.filled).sort((a, b) => a.offsetMs - b.offsetMs)
      const { passed, failed } = session.asserts
      if (session.guide) {
        const result = await publishGuide(config, {
          title: session.title.slice(0, 300), description: [summary, ...recording.warnings].join('\n').slice(0, 11_000),
          environment: {
            capturedAt: new Date(recording.startedAt).toISOString(), url: recording.url, os: platform(), osVersion: release(), browser: 'chromium',
            windowWidth: session.viewport.width, windowHeight: session.viewport.height, timezone: Intl.DateTimeFormat().resolvedOptions().timeZone,
          },
          shots: session.shots, events, durationMs: recording.durationMs,
        })
        await rm(session.dir, { recursive: true, force: true })
        current = null
        return result
      }
      const lines = [`Agent session, verdict ${verdict.toUpperCase()}.`, summary, `Assertions: ${passed} passed, ${failed} failed.`]
      if (recording.warnings.length) lines.push('', ...recording.warnings)
      const link = await upload(config, {
        title: `${verdict.toUpperCase()} · ${session.title}`.slice(0, 300), description: lines.join('\n').slice(0, 11_000),
        environment: {
          capturedAt: new Date(recording.startedAt).toISOString(), url: recording.url, os: platform(), osVersion: release(), browser: 'chromium',
          windowWidth: session.viewport.width, windowHeight: session.viewport.height, timezone: Intl.DateTimeFormat().resolvedOptions().timeZone,
        },
        video: await readFile(session.videoPath), events, durationMs: recording.durationMs,
      })
      await rm(session.dir, { recursive: true, force: true })
      current = null
      return {
        url: link, verdict, assertions: session.asserts, summary: networkSummary(events),
        ...(saveTest ? { testSaved: false, testNote: 'Only the native zapp-browser server can save a test.' } : {}),
      }
    },

    async cancel() {
      if (!current) return { cancelled: false }
      await closeBrowser(current)
      await rm(current.dir, { recursive: true, force: true })
      current = null
      return { cancelled: true }
    },
  }

  async function callTool({ name, arguments: args = {} } = {}) {
    const tool = TOOLS[name]
    if (!tool) throw rpcError(-32602, `Unknown tool ${name}`)
    const problem = validate(tool.schema, args)
    if (problem) return { ...text(`Invalid arguments for ${name}: ${problem}`), isError: true }
    try {
      const result = await tool.run(args, ctx)
      return result?.image ? { content: [{ type: 'image', data: result.image, mimeType: result.mimeType ?? 'image/png' }] } : text(result)
    } catch (error) {
      return { ...text(error.message), isError: true }
    }
  }

  // One JSON-RPC message in, the response out (undefined for notifications).
  async function handle(message) {
    const { id, method, params } = message ?? {}
    try {
      let result
      if (method === 'initialize') {
        result = {
          protocolVersion: params?.protocolVersion ?? PROTOCOL_VERSION, capabilities: { tools: {} },
          serverInfo: { name: 'zapp-playwright', version }
        }
      } else if (method === 'ping') result = {}
      else if (method === 'tools/list') {
        result = { tools: Object.entries(TOOLS).map(([name, tool]) => ({ name, description: tool.description, inputSchema: tool.schema })) }
      } else if (method === 'tools/call') result = await callTool(params)
      else if (id === undefined) return
      else throw rpcError(-32601, `Method not found: ${method}`)
      return id === undefined ? undefined : { jsonrpc: '2.0', id, result }
    } catch (error) {
      return id === undefined ? undefined : { jsonrpc: '2.0', id, error: { code: error.code ?? -32603, message: error.message } }
    }
  }

  return { handle, close: () => ctx.cancel() }
}

// Reads requests from stdin and writes responses to stdout until stdin closes. Logs go to stderr only.
export async function serve({ input = process.stdin, output = process.stdout, mcp = createMcp() } = {}) {
  let queue = Promise.resolve()
  const write = (message) => message && output.write(`${JSON.stringify(message)}\n`)
  createInterface({ input }).on('line', (line) => {
    if (!line.trim()) return
    let message
    try { message = JSON.parse(line) } catch { return write({ jsonrpc: '2.0', id: null, error: { code: -32700, message: 'Parse error' } }) }
    queue = queue.then(() => mcp.handle(message)).then(write)
  })
  await new Promise((resolve) => input.on('close', resolve))
  await queue
  await mcp.close()
}
