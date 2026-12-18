import assert from 'node:assert/strict'
import test from 'node:test'
import { serverBase } from '../src/auth.js'

test('serverBase preserves a deployment path and removes trailing slashes', () => {
  assert.equal(serverBase('https://usezapp.app/app/'), 'https://usezapp.app/app')
})

test('serverBase rejects URL credentials, queries, and fragments', () => {
  for (const value of [
    'https://user:password@usezapp.app/app',
    'https://usezapp.app/app?next=/login',
    'https://usezapp.app/app#login',
  ]) assert.throws(() => serverBase(value), /without credentials, query or fragment/)
})
