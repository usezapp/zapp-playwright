import { test } from 'node:test'
import assert from 'node:assert/strict'
import { isFailedRequest, parseReportLink } from '../src/report-read.js'

test('a report link gives the API base, the id and the share token', () => {
  assert.deepEqual(parseReportLink('https://7rfq6.usezapp.app/app/s/4BVXW3FJA5CB21ANC347Z9MQ45'), {
    base: 'https://7rfq6.usezapp.app/api/v1', id: '4BVXW3FJA5CB21ANC347Z9MQ45', shareToken: undefined,
  })
  assert.equal(parseReportLink('https://zapp.test/s/ABC123/#share=tok').shareToken, 'tok')
  assert.equal(parseReportLink('http://localhost:3000/app/s/ABC').base, 'http://localhost:3000/api/v1')
})

test('only report links on https (or localhost) are read', () => {
  assert.throws(() => parseReportLink('nope'), /not a valid absolute URL/)
  assert.throws(() => parseReportLink('http://zapp.test/s/ABC'), /https/)
  assert.throws(() => parseReportLink('file:///etc/passwd'), /https/)
  assert.throws(() => parseReportLink('https://zapp.test/app/reports'), /not a Zapp report link/)
})

test('a request that got a 2xx or 3xx answer is not a failure, even when it was cancelled', () => {
  assert.equal(isFailedRequest({ status: 206, failed: true }), false)
  assert.equal(isFailedRequest({ status: 200 }), false)
  assert.equal(isFailedRequest({ failed: true }), true)
  assert.equal(isFailedRequest({ status: 404 }), true)
  assert.equal(isFailedRequest({ status: 500, failed: true }), true)
})
