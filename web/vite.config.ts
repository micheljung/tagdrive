import { defineConfig } from 'vitest/config';
import { svelte } from '@sveltejs/vite-plugin-svelte';

// Plain SPA: the Rust server embeds `dist/` (crates/tagdrive-server/build.rs) and serves `index.html` for every
// non-API path. Hashed files live under `assets/` and are served `immutable`.
export default defineConfig({
  plugins: [svelte()],
  build: {
    target: 'es2022',
    assetsDir: 'assets',
    // Inline nothing: the CSP forbids `data:` fonts/scripts and inline styles.
    assetsInlineLimit: 0,
    modulePreload: { polyfill: false },
    sourcemap: false,
  },
  server: {
    // `npm run dev` against a local `tagdrive` on :8080 (public_url must then be http://localhost:5173).
    proxy: {
      '/api': 'http://127.0.0.1:8080',
      '/auth': 'http://127.0.0.1:8080',
    },
  },
  test: {
    include: ['src/**/*.test.ts'],
    environment: 'node',
  },
});
