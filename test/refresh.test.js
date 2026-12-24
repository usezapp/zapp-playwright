import { test } from 'node:test'
import assert from 'node:assert/strict'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fresh, saveCredentials } from '../src/auth.js'

test('a saved login whose token endpoint is another site is not refreshed', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'zapp-refresh-'))
  process.env.ZAPP_CONFIG_DIR = dir
  try {
    await saveCredentials({
      origin: 'https://zapp.example.invalid', access_token: 'a', refresh_token: 'r', expires_at: 0,
      token_endpoint: 'https://other.example.invalid/token', clients: { 'https://zapp.example.invalid': 'c' },
    })
    await assert.rejects(fresh(), /not its own address/)
  } finally {
    delete process.env.ZAPP_CONFIG_DIR
    await rm(dir, { recursive: true, force: true })
  }
})
