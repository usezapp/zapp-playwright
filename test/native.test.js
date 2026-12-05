import { test } from 'node:test'
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { createMcp } from '../src/mcp.js'

// The Rust server (native/zapp-browser) must offer the same tools and schemas as the Node one. It uses the debug build
// that `bun run test:native` makes (never a release build that may be stale), and skips when that is not built.
const built = [new URL('../native/zapp-browser/target/debug/zapp-browser', import.meta.url)].find((url) => existsSync(url))

test('the native server lists the same tools and schemas as the Node server', { skip: !built && 'native/zapp-browser is not built' }, async () => {
  const child = spawn(built.pathname, [], { stdio: ['pipe', 'pipe', 'inherit'] })
  let out = ''
  child.stdout.on('data', (chunk) => { out += chunk })
  child.stdin.end(`${JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/list' })}\n`)
  await new Promise((resolve) => child.on('close', resolve))
  const native = JSON.parse(out).result.tools
  const node = (await createMcp().handle({ jsonrpc: '2.0', id: 1, method: 'tools/list' })).result.tools
  assert.deepEqual(native, node)
})
