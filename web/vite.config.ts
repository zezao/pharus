import { defineConfig } from 'vitest/config';
import preact from '@preact/preset-vite';

const apiTarget = 'http://127.0.0.1:8080';

export default defineConfig({
  base: '/ui/',
  plugins: [preact()],
  server: {
    proxy: {
      '/health': apiTarget,
      '/frames': apiTarget,
      '/cameras': apiTarget,
      '/labels': apiTarget,
      '/config': apiTarget,
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    assetsDir: 'assets',
    cssCodeSplit: false,
    sourcemap: false,
    assetsInlineLimit: 0,
    modulePreload: { polyfill: false },
    rollupOptions: {
      output: {
        entryFileNames: 'assets/app.js',
        chunkFileNames: 'assets/[name].js',
        assetFileNames: (assetInfo) => {
          const name = assetInfo.name ?? '';
          if (name.endsWith('.css')) {
            return 'assets/app.css';
          }
          return 'assets/[name][extname]';
        },
      },
    },
  },
  test: {
    environment: 'jsdom',
    setupFiles: './src/test-setup.ts',
    include: ['src/**/*.test.{ts,tsx}'],
    restoreMocks: true,
  },
});
