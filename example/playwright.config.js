import { defineConfig } from '@playwright/test'

export default defineConfig({
  testDir: '.',
  reporter: [['../src/reporter.js']],
  use: { baseURL: 'http://127.0.0.1:4173', browserName: 'chromium' },
  webServer: { command: 'node server.js', url: 'http://127.0.0.1:4173', reuseExistingServer: true },
})
