import { defineConfig } from '@playwright/test'

// Only for `make screenshots` (scripts/screenshots.sh), which runs it in the
// Playwright image, without network access, against the built page.
export default defineConfig({
  testDir: 'e2e',
  // Not screen-selection.test.ts: that one is for Vitest, not Playwright.
  testMatch: '**/*.spec.ts',
  outputDir: 'screenshots/.results',
  reporter: 'list',
  use: {
    baseURL: 'http://127.0.0.1:4173',
    colorScheme: 'light',
    // The same dates and numbers on every host.
    locale: 'en-US',
    timezoneId: 'UTC',
  },
  webServer: {
    command: 'npx vite preview --host 127.0.0.1 --port 4173 --strictPort',
    url: 'http://127.0.0.1:4173',
    reuseExistingServer: false,
  },
})
