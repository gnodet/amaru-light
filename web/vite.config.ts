import { fileURLToPath } from 'node:url'
import tailwindcss from '@tailwindcss/vite'
import { tanstackRouter } from '@tanstack/router-plugin/vite'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vitest/config'

// The daemon serves the build from web/dist (embedded in the binary).
// `npm run dev` proxies the API and the host routes to a daemon started
// with `amaru serve`.
export default defineConfig({
  plugins: [tanstackRouter({ target: 'react', autoCodeSplitting: true }), react(), tailwindcss()],
  resolve: {
    alias: {
      '@': fileURLToPath(new URL('./src', import.meta.url)),
    },
  },
  server: {
    proxy: {
      '/api': process.env.AMARU_URL ?? 'http://127.0.0.1:8765',
      // Remote hosts reach the daemon through /host/v1/*. The poll is a long
      // poll, so the proxy must not time it out.
      '/host': {
        target: process.env.AMARU_URL ?? 'http://127.0.0.1:8765',
        timeout: 0,
        proxyTimeout: 0,
      },
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    // The daemon's CSP allows no inline script or style.
    assetsInlineLimit: 0,
    modulePreload: { polyfill: false },
    // One local page: a single vendor chunk loads once and is cached.
    chunkSizeWarningLimit: 800,
  },
  test: {
    include: ['src/**/*.test.{ts,tsx}'],
    environment: 'node',
  },
})
