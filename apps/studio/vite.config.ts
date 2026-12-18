import tailwindcss from '@tailwindcss/vite';
import react from '@vitejs/plugin-react';
import { defineConfig } from 'vite';

// Relative base + hash routing: the built app works from any folder of a static host.
export default defineConfig({
  base: './',
  // Several dev servers can run from this folder at once (one per person or agent): give each its own cache.
  cacheDir: process.env.STUDIO_CACHE ?? 'node_modules/.vite',
  plugins: [react(), tailwindcss()],
  resolve: { alias: { '@': new URL('./src', import.meta.url).pathname } },
  server: { port: 5199, strictPort: true, host: '127.0.0.1' },
  preview: { port: 5198, strictPort: true, host: '127.0.0.1' },
  build: {
    outDir: 'dist',
    sourcemap: false,
    chunkSizeWarningLimit: 2500,
    // index.html is the app. dev/*.html are standalone pages for checking one layer on its own.
    rollupOptions: { input: { index: 'index.html', sim: 'dev/sim.html', kit: 'dev/kit.html', modes: 'dev/modes.html', plan: 'dev/plan.html', spotlight: 'dev/spotlight.html' } },
  },
});
