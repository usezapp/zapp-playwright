import { spawn } from 'node:child_process'
import { open, writeFile } from 'node:fs/promises'
import { createInterface } from 'node:readline'
import { resolveConfig } from './auth.js'

const MAX_REQUEST = 512 * 1024
const RUN_TIMEOUT = 180_000

function httpUrl(value) {
  let url
  try {
    url = new URL(value)
  } catch {
    throw new Error('Expected an HTTP(S) URL.')
  }
  if (!['https:', 'http:'].includes(url.protocol) || url.username || url.password) {
    throw new Error('Expected an HTTP(S) URL without credentials.')
  }
  return url
}

export async function exportTest(reportId, output, options) {
  if (!/^[a-z\d_-]{1,128}$/i.test(reportId)) throw new Error('Invalid report ID.')
  const config = await resolveConfig(options)
  if (!config.url || !config.token) throw new Error('Sign in and select the report workspace before exporting a test.')
  const base = httpUrl(config.url)
  const url = new URL(`${base.pathname.replace(/\/+$/, '')}/api/v1/reports/${reportId}/browser-test`, base.origin)
  const response = await fetch(url, {
    headers: { Authorization: `Bearer ${config.token}` },
    redirect: 'error',
    signal: AbortSignal.timeout(15_000),
  })
  if (!response.ok) throw new Error(`Could not read the saved test (HTTP ${response.status}). Select its workspace and sign in again if needed.`)
  const test = await response.json()
  if (test.version !== 1 || !Array.isArray(test.steps)) throw new Error('Unsupported saved test format.')
  await writeFile(output, JSON.stringify(test, null, 2) + '\n', { mode: 0o600, flag: 'wx' })
}

function retarget(test, origin) {
  const target = httpUrl(origin)
  if (target.pathname !== '/' || target.search || target.hash) throw new Error('The target must be an origin without a path, query, or fragment.')
  const source = httpUrl(test.url).origin
  const replace = (value) => {
    const url = httpUrl(value)
    if (url.origin !== source) throw new Error('The saved test has an absolute URL outside its original target.')
    return target.origin + url.pathname + url.search + url.hash
  }
  return {
    ...test,
    url: replace(test.url),
    steps: test.steps.map((step) => {
      const url = step?.args?.url
      if (step?.action === 'navigate' || (step?.action === 'expect' && typeof url === 'string' && /^(?:https?:|\/\/)/i.test(url))) {
        return { ...step, args: { ...step.args, url: replace(url) } }
      }
      return step
    }),
  }
}

export async function repeatTest(binary, file, origin) {
  const handle = await open(file, 'r')
  let test
  try {
    const stat = await handle.stat()
    if (!stat.isFile() || stat.size > MAX_REQUEST) throw new Error('Use a saved test file within the runner size limit.')
    const buffer = await handle.readFile()
    if (buffer.byteLength > MAX_REQUEST) throw new Error('Saved test exceeds the runner size limit.')
    try {
      test = JSON.parse(buffer.toString('utf8'))
    } catch {
      throw new Error('Saved test must contain valid JSON.')
    }
  } finally {
    await handle.close()
  }
  if (test?.version !== 1 || !Array.isArray(test.steps)) throw new Error('Unsupported saved test format.')
  if (origin) test = retarget(test, origin)
  let inputs
  try {
    inputs = JSON.parse(process.env.ZAPP_REPEAT_INPUTS ?? '{}')
    if (!inputs || Array.isArray(inputs) || typeof inputs !== 'object' ||
        Object.entries(inputs).some(([key, value]) => !/^input-[1-9]\d*$/.test(key) || typeof value !== 'string')) throw new Error()
  } catch {
    throw new Error('ZAPP_REPEAT_INPUTS must be a JSON object of input-N string values.')
  }
  const request = JSON.stringify({ test, inputs }) + '\n'
  if (Buffer.byteLength(request) > MAX_REQUEST) throw new Error('Saved test and inputs exceed the runner size limit.')
  // Inputs travel over stdin. The native runner treats an early EOF as cancellation.
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith('ZAPP_')))
  const child = spawn(binary, ['repeat'], { env, stdio: ['pipe', 'pipe', 'ignore'] })
  let outcome
  const output = createInterface({ input: child.stdout })
  output.on('line', (line) => {
    try {
      const value = JSON.parse(line)
      if (['passed', 'failed', 'unavailable', 'stopped'].includes(value?.status)) {
        // stdout is consumed by CI. Only print the verdict and numeric metadata.
        outcome = { status: value.status, step: value.step, assertionsPassed: value.assertionsPassed, durationMs: value.durationMs }
      }
    } catch { /* Ignore progress and lines outside the runner protocol. */ }
  })
  child.stdin.on('error', () => { /* A child exiting is handled by its close event. */ })
  const stop = () => child.stdin.end()
  const timeout = setTimeout(stop, RUN_TIMEOUT)
  const kill = setTimeout(() => child.kill('SIGKILL'), RUN_TIMEOUT + 5_000)
  process.once('SIGINT', stop)
  process.once('SIGTERM', stop)
  try {
    const closed = new Promise((resolve, reject) => {
      child.once('error', () => reject(new Error('Could not launch zapp-browser.')))
      child.once('close', resolve)
    })
    child.stdin.write(request)
    const code = await closed
    if (code !== 0 || !outcome) throw new Error('zapp-browser stopped without a test verdict.')
    return outcome
  } finally {
    clearTimeout(timeout)
    clearTimeout(kill)
    process.removeListener('SIGINT', stop)
    process.removeListener('SIGTERM', stop)
    output.close()
  }
}
