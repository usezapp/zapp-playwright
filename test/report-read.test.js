import { test } from 'node:test'
import assert from 'node:assert/strict'
import { ffmpegArgs, isFailedRequest, openReport, parseReportLink } from '../src/report-read.js'

test('a report link gives the origin, the id and the share token', () => {
  assert.deepEqual(parseReportLink('https://7rfq6.usezapp.app/app/s/4BVXW3FJA5CB21ANC347Z9MQ45'), {
    origin: 'https://7rfq6.usezapp.app', base: 'https://7rfq6.usezapp.app/app', id: '4BVXW3FJA5CB21ANC347Z9MQ45', shareToken: undefined,
  })
  assert.equal(parseReportLink('https://zapp.test/s/ABC123/#share=tok').shareToken, 'tok')
  assert.equal(parseReportLink('http://localhost:3000/app/s/ABC').origin, 'http://localhost:3000')
})

test('the sign-in is only used on the server it belongs to', () => {
  const signedIn = { url: 'https://zapp.test/app', token: 'zk_secret' }
  assert.equal(openReport('https://zapp.test/app/s/ABC', signedIn).signedIn, true)
  assert.equal(openReport('https://elsewhere.test/app/s/ABC', signedIn).signedIn, false)
  assert.equal(openReport('https://zapp.test/app/s/ABC', {}).signedIn, false)
  assert.equal(openReport('https://zapp.test/app/s/ABC', null).signedIn, false)
})

test('only report links on https (or localhost) are read', () => {
  assert.throws(() => parseReportLink('nope'), /not a valid absolute URL/)
  assert.throws(() => parseReportLink('http://zapp.test/s/ABC'), /https/)
  assert.throws(() => parseReportLink('file:///etc/passwd'), /https/)
  assert.throws(() => parseReportLink('https://zapp.test/app/reports'), /not a Zapp report link/)
})

test('ffmpeg only opens http(s) and seeks before it reads', () => {
  const args = ffmpegArgs('https://media.test/v.webm?sig=1', 12.5)
  assert.deepEqual(args.slice(args.indexOf('-protocol_whitelist'), args.indexOf('-protocol_whitelist') + 2), ['-protocol_whitelist', 'https,http,tls,tcp,crypto'])
  assert.ok(args.indexOf('-ss') < args.indexOf('-i'))
  assert.equal(args[args.indexOf('-ss') + 1], '12.5')
  assert.throws(() => ffmpegArgs('file:///etc/passwd', 0), /http\(s\)/)
})

test('a request that got a 2xx or 3xx answer is not a failure, even when it was cancelled', () => {
  assert.equal(isFailedRequest({ status: 206, failed: true }), false)
  assert.equal(isFailedRequest({ status: 200 }), false)
  assert.equal(isFailedRequest({ failed: true }), true)
  assert.equal(isFailedRequest({ status: 404 }), true)
  assert.equal(isFailedRequest({ status: 500, failed: true }), true)
})

test('a report is read from the path its link is under, signed in or not', async () => {
  const asked = async (link, config) => {
    const urls = []
    const answer = { id: 'ABC', items: [], result: { structuredContent: { id: 'ABC' } } }
    await openReport(link, config, async (url) => { urls.push(url); return Response.json(answer) }).report()
    return urls[0]
  }
  const signedIn = { url: 'https://zapp.test/app', token: 'zk_secret' }
  assert.equal(await asked('https://zapp.test/app/s/ABC', signedIn), 'https://zapp.test/app/mcp')
  assert.equal(await asked('https://zapp.test/app/s/ABC', null), 'https://zapp.test/app/api/v1/reports/ABC')
  assert.equal(await asked('https://zapp.test/s/ABC', { ...signedIn, url: 'https://zapp.test' }), 'https://zapp.test/mcp')
  assert.equal(await asked('https://zapp.test/s/ABC', null), 'https://zapp.test/api/v1/reports/ABC')
})
