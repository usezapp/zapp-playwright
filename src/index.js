// The test fixture. It records the page as a video and collects console and network events while the test
// runs, then attaches both to the test result. The reporter (./reporter.js) adds the test's steps and
// assertions and uploads everything to Zapp. Nothing here reads the DOM for the test author or the agent.

import { test as base, expect } from '@playwright/test'
import { recordPage } from './record.js'

export const test = base.extend({
  page: async ({ page, browserName }, use, testInfo) => {
    const videoPath = testInfo.outputPath('zapp.webm')
    const recording = await recordPage(page, browserName, videoPath)
    await use(page)
    const data = await recording.stop()
    await testInfo.attach('zapp-video', { path: videoPath, contentType: 'video/webm' })
    await testInfo.attach('zapp-events', { contentType: 'application/json', body: JSON.stringify(data) })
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
