// Opens a browser on a login page. You sign in yourself; once the page leaves /login, the session is saved
// to the given file and the browser closes. Saves cookies, localStorage and IndexedDB (Playwright storage
// state) plus sessionStorage, which storage state leaves out, under `sessionStorage`.
// Usage: node scripts/save-login.mjs <login-url> <output.json>
import { writeFile } from 'node:fs/promises'
import { chromium } from '@playwright/test'

const [url, out] = process.argv.slice(2)
// The installed Google Chrome: Playwright's own download here is the headless shell, which has no window.
const browser = await chromium.launch({ headless: false, channel: 'chrome' })
const context = await browser.newContext()
const page = await context.newPage()
await page.goto(url)
console.log('Sign in in the browser window. Waiting...')
await page.waitForURL((current) => !current.pathname.startsWith('/login'), { timeout: 5 * 60_000 })
await page.waitForLoadState('networkidle').catch(() => {})
const state = await context.storageState({ indexedDB: true })
const origin = new URL(page.url()).origin
const sessionStorage = await page.evaluate(() => Object.fromEntries(Object.entries(window.sessionStorage)))
await writeFile(out, JSON.stringify({ ...state, sessionStorage: { origin, items: sessionStorage } }, null, 2))
console.log(`Session saved to ${out}`)
console.log(`  cookies: ${state.cookies.length}`)
for (const entry of state.origins) {
  console.log(`  ${entry.origin}: localStorage ${entry.localStorage.length} keys, IndexedDB ${entry.indexedDB?.length ?? 0} databases`)
}
console.log(`  sessionStorage (${origin}): ${Object.keys(sessionStorage).length} keys`)
await browser.close()
