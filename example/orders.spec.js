import { test, expect } from '../src/index.js'

test('loads the orders list', async ({ page }) => {
  await test.step('Open the orders page', async () => {
    await page.goto('/')
  })
  await test.step('Load orders', async () => {
    await page.getByTestId('load').click()
    await expect(page.getByTestId('orders').getByRole('listitem')).toHaveCount(2)
    await expect(page.getByTestId('orders')).toContainText('#1002 Grinder')
  })
})
